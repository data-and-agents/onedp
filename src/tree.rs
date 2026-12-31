use crate::Result;
use rustix::fs::{fstat, open, openat, statat, AtFlags, Dir, FileType, Mode, OFlags, Stat, CWD};
use rustix::io::Errno;
use std::{
    fs::File,
    os::fd::{AsFd, OwnedFd},
    path::Path,
};

pub(crate) const STATE: &str = ".onedp";
pub(crate) const CONFIG: &str = "onedp.json";
const DIRECTORY: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);

pub(crate) fn directory(path: &Path) -> Result<OwnedFd> {
    Ok(open(path, DIRECTORY, Mode::empty())?)
}

pub(crate) fn reserved(name: &str) -> bool {
    reserved_bytes(name.as_bytes())
}

fn reserved_bytes(name: &[u8]) -> bool {
    name.eq_ignore_ascii_case(STATE.as_bytes()) || name.eq_ignore_ascii_case(b".git")
}

pub(crate) fn valid_path(path: &str) -> bool {
    path.split('/')
        .all(|name| !name.is_empty() && name != "." && name != ".." && !reserved(name))
}

pub(crate) fn marked(path: &Path) -> Result<bool> {
    marked_at(CWD, path)
}

pub(crate) fn legacy(path: &Path) -> Result<bool> {
    legacy_at(CWD, path)
}

pub(crate) fn visit(
    root: &Path,
    mut visit_file: impl FnMut(&str, File, bool) -> Result<()>,
) -> Result<()> {
    walk(&directory(root)?, "", 0, &mut visit_file)
}

fn walk(
    dir: &OwnedFd,
    prefix: &str,
    depth: usize,
    visit_file: &mut impl FnMut(&str, File, bool) -> Result<()>,
) -> Result<()> {
    if depth > 64 {
        return Err(format!("directory nesting exceeds 64 levels at {prefix:?}").into());
    }
    for entry in Dir::read_from(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        if matches!(name.to_bytes(), b"." | b"..") || reserved_bytes(name.to_bytes()) {
            continue;
        }
        let observed = statat(dir, name, AtFlags::SYMLINK_NOFOLLOW)?;
        let kind = FileType::from_raw_mode(observed.st_mode);
        if !matches!(kind, FileType::Directory | FileType::RegularFile) {
            continue;
        }
        let name_str = name
            .to_str()
            .map_err(|_| "pipeline file names must be UTF-8")?;
        let path = if prefix.is_empty() {
            name_str.to_owned()
        } else {
            format!("{prefix}/{name_str}")
        };

        if kind == FileType::Directory {
            let child = openat(dir, name, DIRECTORY, Mode::empty())?;
            verify_open(&child, &observed, &path)?;
            let relative = Path::new(".");
            if !marked_at(&child, relative)? && !legacy_at(&child, relative)? {
                walk(&child, &path, depth + 1, visit_file)?;
            }
        } else {
            let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
            let child = openat(dir, name, flags, Mode::empty())?;
            let current = verify_open(&child, &observed, &path)?;
            visit_file(&path, File::from(child), current.st_mode & 0o111 != 0)?;
        }
    }
    Ok(())
}

fn verify_open(fd: impl AsFd, observed: &Stat, path: &str) -> Result<Stat> {
    let current = fstat(fd)?;
    if observed.st_dev != current.st_dev
        || observed.st_ino != current.st_ino
        || FileType::from_raw_mode(observed.st_mode) != FileType::from_raw_mode(current.st_mode)
    {
        return Err(format!("file changed during traversal: {path:?}").into());
    }
    Ok(current)
}

fn kind_at(dir: impl AsFd, path: &Path) -> Result<Option<FileType>> {
    match statat(dir, path, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) => Ok(Some(FileType::from_raw_mode(stat.st_mode))),
        Err(Errno::NOENT) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn marked_at(dir: impl AsFd, path: &Path) -> Result<bool> {
    Ok(kind_at(dir, &path.join(STATE))?.is_some())
}

fn legacy_at(dir: impl AsFd, path: &Path) -> Result<bool> {
    Ok(
        kind_at(&dir, &path.join("catalog.sqlite3"))? == Some(FileType::RegularFile)
            && kind_at(&dir, &path.join("objects"))? == Some(FileType::Directory),
    )
}
