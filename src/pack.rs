//! Pack publication runs under the catalog's IMMEDIATE transaction. A durable intent
//! names the one pack the next writer may need to remove after rollback.
use crate::{pipeline::sql_u64, tree, Result};
use rusqlite::{params, Connection, MAIN_DB};
use rustix::fs::{linkat, openat, unlinkat, AtFlags, Mode, OFlags};
use rustix::io::Errno;
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{self, Read, Write},
    os::unix::fs::FileExt,
    path::Path,
};

const PENDING: &str = "pending";
pub(crate) const SCHEMA: &str = "CREATE TABLE objects (
    id INTEGER PRIMARY KEY, digest TEXT UNIQUE NOT NULL,
    pack TEXT, offset INTEGER NOT NULL, size INTEGER NOT NULL
); CREATE INDEX objects_by_pack ON objects(pack)";

pub(crate) struct Writer {
    dir: File,
    file: File,
    hash: Sha256,
    length: u64,
    has_objects: bool,
}

impl Writer {
    pub fn begin(path: &Path, db: &Connection) -> Result<Self> {
        let dir = File::from(tree::directory(path)?);
        match open_read(&dir, "publishing") {
            Ok(f) => {
                if !f.metadata()?.is_file() {
                    return Err("invalid publication record".into());
                }
                let mut bytes = Vec::new();
                f.take(65).read_to_end(&mut bytes)?;
                // A partial record can only precede publication. Keep the record
                // until removal of any uncommitted pack is durable.
                if let Ok(name) = std::str::from_utf8(&bytes) {
                    if valid_name(name)
                        && !db.query_row(
                            "SELECT EXISTS(SELECT 1 FROM objects WHERE pack=?1)",
                            [name],
                            |r| r.get::<_, bool>(0),
                        )?
                    {
                        remove_if_present(&dir, name)?;
                        dir.sync_all()?;
                    }
                }
                unlinkat(&dir, "publishing", AtFlags::empty())?;
            }
            Err(Errno::NOENT) => (),
            Err(e) => return Err(e.into()),
        }
        remove_if_present(&dir, PENDING)?;
        dir.sync_all()?;
        let file = create(&dir, PENDING)?;
        Ok(Self {
            dir,
            file,
            hash: Sha256::new(),
            length: 0,
            has_objects: false,
        })
    }

    pub fn append(
        &mut self,
        db: &Connection,
        source: &mut File,
        digest: &str,
        size: u64,
    ) -> Result<i64> {
        let offset = self.length;
        let mut buf = [0; 65536];
        loop {
            let n = source.read(&mut buf)?;
            if n == 0 {
                break;
            }
            self.file.write_all(&buf[..n])?;
            self.hash.update(&buf[..n]);
            self.length += n as u64;
        }
        if self.length - offset != size {
            return Err("staged object changed length".into());
        }
        db.execute(
            "INSERT INTO objects(digest,offset,size) VALUES(?1,?2,?3)",
            params![digest, i64::try_from(offset)?, i64::try_from(size)?],
        )?;
        self.has_objects = true;
        Ok(db.last_insert_rowid())
    }

    pub fn publish(&self, db: &Connection) -> Result<()> {
        if self.has_objects {
            let name = hex::encode(self.hash.clone().finalize());
            self.file.sync_all()?;
            let mut intent = create(&self.dir, "publishing")?;
            intent.write_all(name.as_bytes())?;
            intent.sync_all()?;
            self.dir.sync_all()?;
            match linkat(
                &self.dir,
                PENDING,
                &self.dir,
                name.as_str(),
                AtFlags::empty(),
            ) {
                Ok(()) => (),
                Err(Errno::EXIST) => {
                    let mut hash = Sha256::new();
                    io::copy(&mut open_pack(&self.dir, &name)?, &mut hash)?;
                    if hex::encode(hash.finalize()) != name {
                        return Err("existing pack failed verification".into());
                    }
                }
                Err(e) => return Err(e.into()),
            }
            unlinkat(&self.dir, PENDING, AtFlags::empty())?;
            self.dir.sync_all()?;
            db.execute("UPDATE objects SET pack=?1 WHERE pack IS NULL", [name])?;
        }
        Ok(())
    }
}

fn open_read(dir: &File, name: &str) -> rustix::io::Result<File> {
    Ok(File::from(openat(
        dir,
        name,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )?))
}

fn create(dir: &File, name: &str) -> rustix::io::Result<File> {
    Ok(File::from(openat(
        dir,
        name,
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC,
        Mode::RUSR | Mode::WUSR,
    )?))
}

fn remove_if_present(dir: &File, name: &str) -> rustix::io::Result<()> {
    match unlinkat(dir, name, AtFlags::empty()) {
        Err(Errno::NOENT) => Ok(()),
        result => result,
    }
}

fn valid_name(name: &str) -> bool {
    name.len() == 64
        && name
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn open_pack(dir: &File, name: &str) -> Result<File> {
    if !valid_name(name) {
        return Err("invalid pack digest".into());
    }
    let f = open_read(dir, name)?;
    if !f.metadata()?.is_file() {
        return Err("invalid pack file".into());
    }
    Ok(f)
}

pub(crate) enum Payload<'a> {
    Legacy {
        db: &'a Connection,
        id: i64,
        len: usize,
    },
    Packed {
        file: File,
        start: u64,
        len: usize,
    },
}

impl<'a> Payload<'a> {
    pub fn open(db: &'a Connection, dir: Option<&Path>, digest: &str, size: u64) -> Result<Self> {
        let len = usize::try_from(size)?;
        if let Some(dir) = dir {
            let (name, start, length): (String, u64, u64) = db.query_row(
                "SELECT pack,offset,size FROM objects WHERE digest=?1",
                [digest],
                |r| Ok((r.get(0)?, sql_u64(r, 1)?, sql_u64(r, 2)?)),
            )?;
            let file = open_pack(&File::from(tree::directory(dir)?), &name)?;
            let file_size = file.metadata()?.len();
            if size != length || start.checked_add(size).is_none_or(|end| end > file_size) {
                return Err("stored contents failed verification".into());
            }
            Ok(Self::Packed { file, start, len })
        } else {
            let (id, length): (i64, u64) = db.query_row(
                "SELECT id,length(content) FROM objects WHERE digest=?1",
                [digest],
                |r| Ok((r.get(0)?, sql_u64(r, 1)?)),
            )?;
            if size != length {
                return Err("stored contents failed verification".into());
            }
            Ok(Self::Legacy { db, id, len })
        }
    }

    pub fn len(&self) -> usize {
        match self {
            Self::Legacy { len, .. } | Self::Packed { len, .. } => *len,
        }
    }

    pub fn read_at_exact(&self, bytes: &mut [u8], offset: usize) -> Result<()> {
        if offset
            .checked_add(bytes.len())
            .is_none_or(|end| end > self.len())
        {
            return Err("range exceeds object".into());
        }
        match self {
            Self::Legacy { db, id, .. } => db
                .blob_open(MAIN_DB, "objects", "content", *id, true)?
                .read_at_exact(bytes, offset)?,
            Self::Packed { file, start, .. } => file.read_exact_at(bytes, start + offset as u64)?,
        }
        Ok(())
    }

    pub fn copy_verified(&self, digest: &str, out: &mut impl Write) -> Result<()> {
        let mut buffer = [0; 65536];
        let mut hash = Sha256::new();
        for offset in (0..self.len()).step_by(buffer.len()) {
            let size = buffer.len().min(self.len() - offset);
            let bytes = &mut buffer[..size];
            self.read_at_exact(bytes, offset)?;
            hash.update(&*bytes);
            out.write_all(bytes)?;
        }
        if hex::encode(hash.finalize()) != digest {
            return Err("stored contents failed verification".into());
        }
        Ok(())
    }
}
