use crate::{graph, tree, Result};
use rusqlite::{
    blob::{Blob, ZeroBlob},
    params, Connection, DatabaseName, OpenFlags, OptionalExtension, TransactionBehavior,
};
use rustix::fs::{renameat_with, RenameFlags};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    ffi::OsStr,
    fs::{self, DirBuilder, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const FORMAT: i64 = 1;
const DB_FILE: &str = "history.sqlite3";
const MAX_FILE: u64 = 256 << 20;
const MAX_TREE: u64 = 1 << 30;
const MAX_CATALOG: u64 = 4 << 30;
const MAX_CONFIG: u64 = 64 << 10;
const MAX_MESSAGE: usize = 4096;

const SCHEMA: &str = "
    CREATE TABLE snapshots (
        id INTEGER PRIMARY KEY,
        parent INTEGER REFERENCES snapshots(id),
        created_at INTEGER NOT NULL,
        message TEXT NOT NULL,
        run TEXT
    );
    CREATE TABLE objects (
        id INTEGER PRIMARY KEY,
        digest TEXT UNIQUE NOT NULL,
        content BLOB NOT NULL
    );
    CREATE TABLE files (
        snapshot INTEGER NOT NULL REFERENCES snapshots(id),
        path TEXT NOT NULL,
        object INTEGER NOT NULL REFERENCES objects(id),
        size INTEGER NOT NULL,
        executable INTEGER NOT NULL,
        PRIMARY KEY (snapshot, path)
    );
";

pub(crate) struct Pipeline {
    root: PathBuf,
    db: Connection,
}

#[derive(Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Version {
    pub digest: String,
    pub size: u64,
    pub executable: bool,
}

impl Version {
    fn restore_mode(&self) -> u32 {
        if self.executable {
            0o700
        } else {
            0o600
        }
    }
}

pub(crate) type Files = BTreeMap<String, Version>;
const MANIFEST: &str = "SELECT f.path,o.digest,f.size,f.executable
    FROM files f LEFT JOIN objects o ON f.object=o.id
    WHERE f.snapshot=?1 AND f.path>coalesce(?2, -1) ORDER BY f.path LIMIT ?3";

fn entry(row: &rusqlite::Row<'_>) -> rusqlite::Result<(String, Version)> {
    Ok((
        row.get(0)?,
        Version {
            digest: row.get(1)?,
            size: row.get(2)?,
            executable: row.get(3)?,
        },
    ))
}

// Snapshot IDs pin immutable rows. Finish each query before returning any row
// to a potentially blocked output consumer. SQLite sorts numbers before text,
// so a NULL cursor (restore) includes even an invalid empty path for validation.
const MANIFEST_BATCH: u32 = 128;

fn manifest_entries<'db>(
    db: &'db Connection,
    sql: &'static str,
    id: Option<i64>,
    after: Option<&str>,
    limit: Option<u32>,
    batch_size: u32,
) -> impl Iterator<Item = Result<(String, Version)>> + 'db {
    let mut after = after.map(str::to_owned);
    let mut remaining = limit.map_or(u64::MAX, u64::from);
    std::iter::from_fn(move || {
        let count = remaining.min(u64::from(batch_size));
        if count == 0 {
            return None;
        }
        let mut page = Vec::with_capacity(count as usize);
        let result = (|| -> Result<()> {
            let mut statement = db.prepare_cached(sql)?;
            let rows = statement.query_map(params![id, after, count], entry)?;
            for row in rows {
                page.push(Ok(row?));
            }
            Ok(())
        })();
        remaining = if page.len() == count as usize {
            remaining - count
        } else {
            0
        };
        if let Some(Ok((path, _))) = page.last() {
            after = Some(path.clone());
        }
        // A limited diff may finish before encountering a later invalid row.
        if let Err(error) = result {
            page.push(Err(error));
            remaining = 0;
        }
        Some(page)
    })
    .flatten()
}

#[derive(Serialize)]
pub(crate) struct Snapshot {
    pub id: i64,
    parent: Option<i64>,
    pub created_at: u64,
    pub message: String,
    run: Option<RunEvidence>,
}

#[derive(Serialize, Deserialize)]
struct RunEvidence {
    before: i64,
    command: Vec<String>,
    exit_code: i32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    command: Vec<String>,
}

impl Pipeline {
    pub(crate) fn init(root: &Path, graph: Option<bool>) -> Result<()> {
        check_directory(root)?;
        for ancestor in root.ancestors() {
            if tree::legacy(ancestor)? {
                return Err(format!(
                    "incompatible repository format at {}. Use a separate directory for onedp history",
                    ancestor.display()
                )
                .into());
            }
        }

        let state = root.join(tree::STATE);
        match DirBuilder::new().mode(0o700).create(&state) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.into()),
        }

        let mut pipeline = Self::open(root, true, false)?;
        let tx = pipeline
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        match format(&tx)? {
            0 => {
                if tx.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema)", [], |row| {
                    row.get::<_, bool>(0)
                })? {
                    return Err("existing catalog has no onedp format version".into());
                }
                tx.execute_batch(SCHEMA)?;
                tx.pragma_update(None, "user_version", FORMAT)?;
            }
            FORMAT => {}
            version => return Err(format!("unsupported onedp catalog version {version}").into()),
        }

        if let Some(enabled) = graph {
            tx.execute_batch("CREATE TABLE IF NOT EXISTS local_settings (name TEXT PRIMARY KEY, enabled INTEGER NOT NULL)")?;
            tx.execute(
                "INSERT OR REPLACE INTO local_settings VALUES ('graph_maintenance', ?1)",
                [enabled],
            )?;
        }
        create_config(root)?;
        ignore_state(root)?;
        tx.commit()?;
        Ok(())
    }

    fn open(root: &Path, create: bool, read_only: bool) -> Result<Self> {
        let state = root.join(tree::STATE);
        let metadata = state.symlink_metadata()?;
        if !metadata.is_dir() || metadata.permissions().mode() & 0o077 != 0 {
            return Err(format!("{} must be a private directory", state.display()).into());
        }
        let path = state.join(DB_FILE);
        match path.symlink_metadata() {
            Ok(meta) if !meta.is_file() => {
                return Err(format!("{} must be a regular file", path.display()).into());
            }
            Ok(_) => {}
            Err(error) if create && error.kind() == io::ErrorKind::NotFound => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Err(format!(
                    "incomplete pipeline at {}; run onedp init there",
                    root.display()
                )
                .into());
            }
            Err(error) => return Err(error.into()),
        }
        let mut flags = if read_only {
            OpenFlags::SQLITE_OPEN_READ_ONLY
        } else {
            OpenFlags::SQLITE_OPEN_READ_WRITE
        } | OpenFlags::SQLITE_OPEN_NOFOLLOW;
        if create {
            flags |= OpenFlags::SQLITE_OPEN_CREATE;
        }
        let db = Connection::open_with_flags(path, flags)?;
        db.busy_timeout(Duration::from_secs(10))?;
        if !read_only {
            db.pragma_update(None, "foreign_keys", true)?;
            db.pragma_update(None, "synchronous", "FULL")?;
            let page_size: u64 = db.pragma_query_value(None, "page_size", |row| row.get(0))?;
            let limit = MAX_CATALOG / page_size;
            let actual: u64 =
                db.pragma_update_and_check(None, "max_page_count", limit, |row| row.get(0))?;
            if actual > limit {
                return Err("pipeline catalog exceeds 4 GiB".into());
            }
        }
        if !create && format(&db)? != FORMAT {
            return Err(format!("incomplete or unsupported pipeline at {}", root.display()).into());
        }

        Ok(Self {
            root: root.to_owned(),
            db,
        })
    }

    pub(crate) fn discover(cwd: &Path) -> Result<Self> {
        Self::discover_with_access(cwd, false)
    }

    pub(crate) fn discover_read_only(cwd: &Path) -> Result<Self> {
        Self::discover_with_access(cwd, true)
    }

    fn discover_with_access(cwd: &Path, read_only: bool) -> Result<Self> {
        check_directory(cwd)?;
        for ancestor in cwd.ancestors() {
            if tree::marked(ancestor)? {
                return Self::open(ancestor, false, read_only);
            }
            if tree::legacy(ancestor)? {
                return Err(format!(
                    "incompatible repository format at {}. Use a separate directory for onedp history",
                    ancestor.display()
                )
                .into());
            }
        }
        Err("no pipeline found. Run onedp init in the pipeline directory".into())
    }

    pub(crate) fn graph_path(&self) -> PathBuf {
        self.root.join(tree::STATE).join("graph.sqlite3")
    }

    pub(crate) fn snapshot_files(&self, snapshot: i64) -> Result<Files> {
        files(&self.db, snapshot)
    }

    pub(crate) fn snapshot_parent(&self, snapshot: i64) -> Result<Option<i64>> {
        Ok(self.db.query_row(
            "SELECT parent FROM snapshots WHERE id = ?1",
            [snapshot],
            |row| row.get(0),
        )?)
    }

    pub(crate) fn evidence_blob(&self, version: &Version) -> Result<Blob<'_>> {
        let object: i64 = self.db.query_row(
            "SELECT id FROM objects WHERE digest = ?1",
            [&version.digest],
            |row| row.get(0),
        )?;
        let blob = self
            .db
            .blob_open(DatabaseName::Main, "objects", "content", object, true)?;
        if blob.size() as u64 != version.size {
            return Err("stored graph source size does not match the snapshot".into());
        }
        Ok(blob)
    }

    pub(crate) fn evidence_bytes(&self, version: &Version) -> Result<Vec<u8>> {
        let mut blob = self.evidence_blob(version)?;
        let mut bytes = Vec::new();
        let (digest, size) = digest_copy(&mut blob, &mut bytes, version.size)?;
        if digest != version.digest || size != version.size {
            return Err("stored graph source failed verification".into());
        }
        Ok(bytes)
    }

    fn graph_maintenance_enabled(&self) -> Result<bool> {
        let has_settings: bool = self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = 'local_settings')",
            [],
            |row| row.get(0),
        )?;
        if !has_settings {
            return Ok(false);
        }
        Ok(self
            .db
            .query_row(
                "SELECT enabled FROM local_settings WHERE name = 'graph_maintenance'",
                [],
                |row| row.get::<_, bool>(0),
            )
            .optional()?
            .unwrap_or(false))
    }

    fn maintain_graph(&self, snapshot: i64) {
        let result = self.graph_maintenance_enabled().and_then(|enabled| {
            if enabled {
                graph::index(self, snapshot, false).map(Some)
            } else {
                Ok(None)
            }
        });
        match result {
            Ok(Some(report)) => eprintln!(
                "onedp: indexed graph for snapshot {snapshot} ({} extracted, {} reused)",
                report.extracted, report.reused,
            ),
            Ok(None) => {}
            Err(error) => eprintln!(
                "onedp: snapshot {snapshot} saved, graph maintenance failed: {error}. After resolving the error, run onedp graph index {snapshot}."
            ),
        }
    }

    pub(crate) fn snapshot(&mut self, message: &str) -> Result<i64> {
        let (id, ()) = self.capture(message, None, |_, _| Ok(()))?;
        self.maintain_graph(id);
        Ok(id)
    }

    fn capture<T>(
        &mut self,
        message: &str,
        run: Option<&RunEvidence>,
        validate: impl FnOnce(&Connection, i64) -> Result<T>,
    ) -> Result<(i64, T)> {
        if message.len() > MAX_MESSAGE {
            return Err("snapshot message exceeds 4096 bytes".into());
        }

        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let parent = head(&tx)?;
        if run.is_some_and(|execution| parent != Some(execution.before)) {
            return Err(
                "pipeline history changed while running; ETL result wasn't recorded".into(),
            );
        }
        let record = run.map(serde_json::to_string).transpose()?;
        tx.execute(
            "INSERT INTO snapshots (parent, created_at, message, run) VALUES (?1, ?2, ?3, ?4)",
            params![
                parent,
                SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs(),
                message,
                record
            ],
        )?;
        let id = tx.last_insert_rowid();

        let mut stage = tempfile::tempfile_in(self.root.join(tree::STATE))?;
        let mut budget = TreeBudget::default();
        tree::visit(&self.root, |path, mut file, executable| {
            stage.set_len(0)?;
            stage.rewind()?;
            let version = budget.observe(path, &mut file, &mut stage, executable)?;
            let object = store(&tx, &mut stage, &version)?;
            tx.execute(
                "INSERT INTO files (snapshot, path, object, size, executable)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![id, path, object, version.size, version.executable],
            )?;
            Ok(())
        })?;
        let validated = validate(&tx, id)?;
        tx.commit()?;
        Ok((id, validated))
    }

    pub(crate) fn run(&mut self) -> Result<i64> {
        let (before, config) = self.capture("Before ETL", None, read_config)?;
        self.maintain_graph(before);
        let mut args = config.command.iter();
        let program = args.next().expect("validated command");
        let status = Command::new(program)
            .args(args)
            .current_dir(&self.root)
            .status()
            .map_err(|error| {
                format!("could not run {program:?} after snapshot {before}: {error}")
            })?;
        if !status.success() {
            return Err(
                format!("ETL failed with {status}; before snapshot {before} is available").into(),
            );
        }
        let evidence = RunEvidence {
            before,
            command: config.command,
            exit_code: 0,
        };
        let (after, ()) = self.capture("After ETL", Some(&evidence), |_, _| Ok(()))?;
        self.maintain_graph(after);
        Ok(after)
    }

    pub(crate) fn head(&self) -> Result<Option<i64>> {
        head(&self.db)
    }

    pub(crate) fn diff(
        &self,
        from: Option<i64>,
        to: Option<i64>,
        after: &str,
        limit: Option<u32>,
        mut emit: impl FnMut(&str, Option<&Version>, Option<&Version>),
    ) -> Result<u64> {
        for id in [from, to].into_iter().flatten() {
            check_snapshot(&self.db, id)?;
        }
        if limit == Some(0) {
            return Ok(0);
        }
        let batch_size = limit.unwrap_or(MANIFEST_BATCH).min(MANIFEST_BATCH);
        let mut left = manifest_entries(&self.db, MANIFEST, from, Some(after), None, batch_size);
        let scratch;
        let (db, sql) = if to.is_some() {
            (&self.db, MANIFEST)
        } else {
            scratch = working_files(&self.root)?;
            (
                &scratch,
                "SELECT path,digest,size,executable FROM working WHERE path>?2 ORDER BY path LIMIT ?3",
            )
        };
        // A diff may scan unchanged rows before reaching its output limit.
        let mut right = manifest_entries(db, sql, to, Some(after), None, batch_size);
        let mut old = left.next().transpose()?;
        let mut new = right.next().transpose()?;
        let mut count = 0;
        loop {
            use std::cmp::Ordering::*;
            let order = match (&old, &new) {
                (Some((a, _)), Some((b, _))) => a.cmp(b),
                (Some(_), None) => Less,
                (None, Some(_)) => Greater,
                (None, None) => break,
            };
            match order {
                Less => {
                    let (p, v) = old.as_ref().unwrap();
                    emit(p, Some(v), None);
                    count += 1;
                }
                Greater => {
                    let (p, v) = new.as_ref().unwrap();
                    emit(p, None, Some(v));
                    count += 1;
                }
                Equal => {
                    let (p, a) = old.as_ref().unwrap();
                    let (_, b) = new.as_ref().unwrap();
                    if a != b {
                        emit(p, Some(a), Some(b));
                        count += 1;
                    }
                }
            }
            if limit.is_some_and(|n| count == u64::from(n)) {
                break;
            }
            if order != Greater {
                old = left.next().transpose()?;
            }
            if order != Less {
                new = right.next().transpose()?;
            }
        }
        Ok(count)
    }

    pub(crate) fn log(&self, limit: u32) -> Result<Vec<Snapshot>> {
        let mut query = self.db.prepare(
            "SELECT id, parent, created_at, message, run FROM snapshots ORDER BY id DESC LIMIT ?1",
        )?;
        let mut rows = query.query([limit])?;
        let mut records = Vec::new();
        while let Some(row) = rows.next()? {
            records.push(snapshot(row)?);
        }
        Ok(records)
    }

    pub(crate) fn lineage(
        &self,
        id: Option<i64>,
        after: &str,
        limit: Option<u32>,
        mut out: impl Write,
    ) -> Result<()> {
        let id = self.require_snapshot(id)?;
        let record = {
            let mut query = self.db.prepare(
                "SELECT id, parent, created_at, message, run FROM snapshots WHERE id = ?1",
            )?;
            let mut rows = query.query([id])?;
            snapshot(
                rows.next()?
                    .ok_or_else(|| format!("unknown snapshot {id}"))?,
            )?
        };
        write!(out, "{{\"schema_version\":{FORMAT},\"snapshot\":")?;
        serde_json::to_writer_pretty(&mut out, &record)?;
        write!(out, ",\"files\":{{")?;
        for (i, item) in manifest_entries(
            &self.db,
            MANIFEST,
            Some(id),
            Some(after),
            limit,
            MANIFEST_BATCH,
        )
        .enumerate()
        {
            let (path, version) = item?;
            if i > 0 {
                out.write_all(b",")?;
            }
            serde_json::to_writer(&mut out, &path)?;
            out.write_all(b":")?;
            serde_json::to_writer(&mut out, &version)?;
        }
        out.write_all(b"},\"gaps\":[\"File entries describe observed bytes and do not establish process reads or writes.\"]}\n")?;
        Ok(())
    }

    pub(crate) fn require_snapshot(&self, id: Option<i64>) -> Result<i64> {
        id.or(head(&self.db)?)
            .ok_or_else(|| "no snapshots yet".into())
    }

    pub(crate) fn restore(
        &self,
        id: Option<i64>,
        path: Option<&str>,
        to: Option<&Path>,
    ) -> Result<PathBuf> {
        let id = self.require_snapshot(id)?;
        let (parent, destination) = self.restore_target(id, to)?;
        let parent_fd = tree::directory(&parent)?;
        let name = destination.file_name().expect("validated destination");
        if destination.symlink_metadata().is_ok() {
            return Err(format!(
                "restore destination already exists: {}",
                destination.display()
            )
            .into());
        }

        // Stage beside the target so publication is one no-replace rename.
        check_snapshot(&self.db, id)?;
        if let Some(path) = path {
            if !tree::valid_path(path) {
                return Err(format!("invalid snapshot path {path:?}").into());
            }
            let (_, version) = self
                .db
                .query_row(
                    "SELECT f.path,o.digest,f.size,f.executable FROM files f
                 LEFT JOIN objects o ON f.object=o.id WHERE f.snapshot=?1 AND f.path=?2",
                    params![id, path],
                    entry,
                )
                .optional()?
                .ok_or_else(|| format!("path {path:?} not found in snapshot {id}"))?;
            let stage = tempfile::Builder::new()
                .prefix(".onedp-restore-")
                .permissions(fs::Permissions::from_mode(0o700))
                .tempdir_in(&parent)?;
            let staged = "file";
            let file = self.write_restored_file(path, &version, &stage.path().join(staged))?;
            file.set_permissions(fs::Permissions::from_mode(version.restore_mode()))?;
            file.sync_all()?;
            renameat_with(
                tree::directory(stage.path())?,
                staged,
                &parent_fd,
                name,
                RenameFlags::NOREPLACE,
            )?;
            return Ok(destination);
        }
        let stage = tempfile::Builder::new()
            .prefix(".onedp-restore-")
            .tempdir_in(&parent)?;
        for item in manifest_entries(&self.db, MANIFEST, Some(id), None, None, MANIFEST_BATCH) {
            let (path, version) = item?;
            if !tree::valid_path(&path) {
                return Err(format!("invalid snapshot path {path:?}").into());
            }
            let output = stage.path().join(&path);
            fs::create_dir_all(output.parent().expect("staged path has a parent"))?;
            self.write_restored_file(&path, &version, &output)?
                .sync_all()?;
        }
        let stage_name = stage
            .path()
            .file_name()
            .expect("staged directory has a name");
        renameat_with(
            &parent_fd,
            stage_name,
            &parent_fd,
            name,
            RenameFlags::NOREPLACE,
        )?;
        let _ = stage.keep();
        Ok(destination)
    }

    fn write_restored_file(&self, path: &str, version: &Version, output: &Path) -> Result<File> {
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(version.restore_mode())
            .open(output)?;
        let object = self.db.query_row(
            "SELECT id FROM objects WHERE digest = ?1",
            [&version.digest],
            |row| row.get(0),
        )?;
        let mut digest = Sha256::new();
        let mut buffer = [0; 64 * 1024];
        let mut offset = 0;
        loop {
            let count = {
                let blob =
                    self.db
                        .blob_open(DatabaseName::Main, "objects", "content", object, true)?;
                if blob.size() as u64 != version.size {
                    return Err(format!("stored contents failed verification for {path:?}").into());
                }
                blob.read_at(&mut buffer, offset)?
            };
            digest.update(&buffer[..count]);
            file.write_all(&buffer[..count])?;
            offset += count;
            if offset as u64 == version.size {
                break;
            }
        }
        if hex::encode(digest.finalize()) != version.digest {
            return Err(format!("stored contents failed verification for {path:?}").into());
        }
        Ok(file)
    }

    fn restore_target(&self, id: i64, to: Option<&Path>) -> Result<(PathBuf, PathBuf)> {
        let default;
        let path = match to {
            Some(path) => path,
            None => {
                let mut outer = self.root.as_path();
                for ancestor in self.root.ancestors().skip(1) {
                    if tree::marked(ancestor)? {
                        outer = ancestor;
                    }
                }
                let base = self.root.file_name().ok_or("pipeline root has no name")?;
                let mut name = base.to_os_string();
                name.push(format!("-restore-{id}"));
                default = outer
                    .parent()
                    .ok_or("choose a restore destination with --to")?
                    .join(name);
                &default
            }
        };
        let name = path
            .file_name()
            .ok_or("restore needs a new directory name")?;
        if name.to_str().is_some_and(tree::reserved) {
            return Err("restore destination is reserved".into());
        }
        let parent = path
            .parent()
            .filter(|dir| !dir.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let parent = parent.canonicalize()?;
        check_directory(&parent)?;
        for ancestor in parent.ancestors() {
            if tree::marked(ancestor)? || tree::legacy(ancestor)? {
                return Err("choose a restore destination outside initialized repositories".into());
            }
        }
        let destination = parent.join(name);
        Ok((parent, destination))
    }
}

fn check_directory(path: &Path) -> Result<()> {
    if path
        .ancestors()
        .filter_map(Path::file_name)
        .filter_map(OsStr::to_str)
        .any(tree::reserved)
    {
        return Err("pipeline commands cannot run inside .onedp or .git".into());
    }
    Ok(())
}

fn create_config(root: &Path) -> Result<()> {
    let path = root.join(tree::CONFIG);
    match path.symlink_metadata() {
        Ok(metadata) if metadata.is_file() => return Ok(()),
        Ok(_) => return Err("onedp.json must be a regular file".into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let mut stage = tempfile::NamedTempFile::new_in(root.join(tree::STATE))?;
    stage.write_all(b"{\n  \"command\": []\n}\n")?;
    stage.as_file().sync_all()?;
    stage.persist_noclobber(path)?;
    Ok(())
}

fn ignore_state(root: &Path) -> Result<()> {
    let mut file = OpenOptions::new()
        .create(true)
        .read(true)
        .append(true)
        .custom_flags(
            rustix::fs::OFlags::NOFOLLOW.bits() as i32 | rustix::fs::OFlags::NONBLOCK.bits() as i32,
        )
        .open(root.join(".gitignore"))?;
    if !file.metadata()?.is_file() {
        return Err(".gitignore must be a regular file".into());
    }
    let length = file.metadata()?.len();
    let start = length.saturating_sub(32);
    file.seek(SeekFrom::Start(start))?;
    let mut tail = [0; 32];
    let tail = &mut tail[..(length - start) as usize];
    file.read_exact(tail)?;
    let rule = b"/.onedp/";
    let last = tail.strip_suffix(b"\n").unwrap_or(tail);
    if !(last.ends_with(b"\n/.onedp/") || (start == 0 && last == rule)) {
        let append = if length == 0 || tail.ends_with(b"\n") {
            &b"/.onedp/\n"[..]
        } else {
            &b"\n/.onedp/\n"[..]
        };
        file.write_all(append)?;
        file.sync_all()?;
    }
    Ok(())
}

fn format(db: &Connection) -> Result<i64> {
    Ok(db.pragma_query_value(None, "user_version", |row| row.get(0))?)
}

fn head(db: &Connection) -> Result<Option<i64>> {
    Ok(db.query_row("SELECT max(id) FROM snapshots", [], |row| row.get(0))?)
}

fn snapshot(row: &rusqlite::Row<'_>) -> Result<Snapshot> {
    let run: Option<String> = row.get(4)?;
    Ok(Snapshot {
        id: row.get(0)?,
        parent: row.get(1)?,
        created_at: row.get(2)?,
        message: row.get(3)?,
        run: run.as_deref().map(serde_json::from_str).transpose()?,
    })
}

fn check_snapshot(db: &Connection, id: i64) -> Result<()> {
    if !db.query_row(
        "SELECT EXISTS(SELECT 1 FROM snapshots WHERE id = ?1)",
        [id],
        |row| row.get::<_, bool>(0),
    )? {
        return Err(format!("unknown snapshot {id}").into());
    }
    Ok(())
}

const FULL_MANIFEST: &str = "SELECT f.path,o.digest,f.size,f.executable FROM files f
    LEFT JOIN objects o ON f.object=o.id WHERE f.snapshot=?1 ORDER BY f.path";

fn files(db: &Connection, id: i64) -> Result<Files> {
    check_snapshot(db, id)?;
    let mut query = db.prepare(FULL_MANIFEST)?;
    let rows = query.query_map([id], entry)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn working_files(root: &Path) -> Result<Connection> {
    let mut db = Connection::open("")?;
    let tx = db.transaction()?;
    tx.execute_batch("CREATE TABLE working(path TEXT PRIMARY KEY, digest TEXT, size INTEGER, executable INTEGER) WITHOUT ROWID")?;
    let mut budget = TreeBudget::default();
    tree::visit(root, |path, mut file, executable| {
        let v = budget.observe(path, &mut file, &mut io::sink(), executable)?;
        tx.prepare_cached("INSERT INTO working VALUES (?1,?2,?3,?4)")?
            .execute(params![path, v.digest, v.size, v.executable])?;
        Ok(())
    })?;
    tx.commit()?;
    Ok(db)
}

fn read_config(db: &Connection, id: i64) -> Result<Config> {
    let (object, size, digest): (i64, u64, String) = db
        .query_row(
            "SELECT files.object, files.size, objects.digest FROM files
             JOIN objects ON files.object = objects.id WHERE files.snapshot = ?1 AND files.path = ?2",
            params![id, tree::CONFIG],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?
        .ok_or("onedp.json must be a regular file in the pipeline")?;
    if size > MAX_CONFIG {
        return Err("onedp.json exceeds 64 KiB".into());
    }
    let mut text = Vec::new();
    let mut blob = db.blob_open(DatabaseName::Main, "objects", "content", object, true)?;
    let (actual, count) = digest_copy(&mut blob, &mut text, size)?;
    if actual != digest || count != size {
        return Err("stored onedp.json failed verification".into());
    }
    let config: Config =
        serde_json::from_slice(&text).map_err(|error| format!("onedp.json: {error}"))?;
    if config.command.first().is_none_or(String::is_empty)
        || config.command.iter().any(|arg| arg.contains('\0'))
    {
        return Err("set onedp.json command to an executable followed by its arguments".into());
    }
    Ok(config)
}

fn store(db: &Connection, staged: &mut File, version: &Version) -> Result<i64> {
    if let Some(id) = db
        .query_row(
            "SELECT id FROM objects WHERE digest = ?1",
            [&version.digest],
            |row| row.get(0),
        )
        .optional()?
    {
        return Ok(id);
    }

    db.execute(
        "INSERT INTO objects (digest, content) VALUES (?1, ?2)",
        params![version.digest, ZeroBlob(i32::try_from(version.size)?)],
    )?;
    let id = db.last_insert_rowid();
    staged.rewind()?;
    let mut blob = db.blob_open(DatabaseName::Main, "objects", "content", id, false)?;
    io::copy(staged, &mut blob)?;
    Ok(id)
}

#[derive(Default)]
struct TreeBudget {
    bytes: u64,
}

impl TreeBudget {
    fn observe(
        &mut self,
        path: &str,
        file: &mut File,
        output: &mut impl Write,
        executable: bool,
    ) -> Result<Version> {
        let limit = MAX_FILE.min(MAX_TREE - self.bytes);
        if file.metadata()?.len() > limit {
            return Err(
                format!("{path:?} exceeds remaining tree or per-file storage limit").into(),
            );
        }
        let (digest, size) = digest_copy(file, output, limit)
            .map_err(|error| format!("could not capture {path:?}: {error}"))?;
        self.bytes += size;
        Ok(Version {
            digest,
            size,
            executable,
        })
    }
}

fn digest_copy(
    input: &mut impl Read,
    output: &mut impl Write,
    limit: u64,
) -> Result<(String, u64)> {
    let mut digest = Sha256::new();
    let mut size = 0;
    let mut buffer = [0; 64 * 1024];
    loop {
        let count = match input.read(&mut buffer) {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            read => read?,
        };
        if count == 0 {
            break;
        }
        size += count as u64;
        if size > limit {
            return Err("file exceeds storage limit".into());
        }
        let bytes = &buffer[..count];
        digest.update(bytes);
        output.write_all(bytes)?;
    }
    Ok((hex::encode(digest.finalize()), size))
}
