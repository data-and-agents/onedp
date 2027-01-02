use crate::{graph, manifest, pack, tree, Result};
use rusqlite::{
    blob::ZeroBlob, params, Connection, OpenFlags, OptionalExtension, TransactionBehavior, MAIN_DB,
};
use rustix::fs::{renameat_with, RenameFlags};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    ffi::OsStr,
    fs::{self, DirBuilder, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    os::unix::{
        fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
        process::{CommandExt, ExitStatusExt},
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicI32, Ordering},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const FORMAT: i64 = 1;
const PACK_FORMAT: i64 = 2;
const DB_FILE: &str = "history.sqlite3";
const MAX_FILE: u64 = 256 << 20;
const MAX_TREE: u64 = 1 << 30;
const MAX_CATALOG: u64 = 4 << 30;
const MAX_CONFIG: u64 = 64 << 10;
const MAX_MESSAGE: usize = 4096;
pub(crate) const DEFAULT_TEXT_MAX_BYTES: u64 = 64 << 10;
pub(crate) const HARD_TEXT_MAX_BYTES: u64 = 1 << 20;

const SCHEMA: &str = "
    CREATE TABLE snapshots (
        id INTEGER PRIMARY KEY,
        parent INTEGER REFERENCES snapshots(id),
        created_at INTEGER NOT NULL,
        message TEXT NOT NULL,
        run TEXT
    );
";

pub(crate) struct Pipeline {
    root: PathBuf,
    db: Connection,
    packs: Option<PathBuf>,
    merkle: bool,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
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
type Entries<'a> = Box<dyn Iterator<Item = Result<(String, Version)>> + 'a>;
const MANIFEST: &str = "SELECT f.path,o.digest,f.size,f.executable
    FROM files f LEFT JOIN objects o ON f.object=o.id
    WHERE f.snapshot=?1 AND f.path>coalesce(?2, -1) ORDER BY f.path LIMIT ?3";

pub(crate) fn sql_u64(row: &rusqlite::Row<'_>, idx: usize) -> rusqlite::Result<u64> {
    let value: i64 = row.get(idx)?;
    u64::try_from(value).map_err(|_| rusqlite::Error::IntegralValueOutOfRange(idx, value))
}

pub(crate) fn entry(row: &rusqlite::Row<'_>) -> rusqlite::Result<(String, Version)> {
    Ok((
        row.get(0)?,
        Version {
            digest: row.get(1)?,
            size: sql_u64(row, 2)?,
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
            let rows = statement.query_map(params![id, after, i64::try_from(count)?], entry)?;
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
    pub run: Option<RunEvidence>,
}

fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Serialize, Deserialize)]
pub(crate) struct RunEvidence {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub declared: Option<Declaration>,
    pub before: i64,
    command: Vec<String>,
    pub exit_code: i32,
    #[serde(default, skip_serializing_if = "is_false")]
    pub timed_out: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
}

#[derive(Serialize, Deserialize, clap::Args)]
pub(crate) struct Declaration {
    /// Self-reported actor for this run only (128 bytes). Saved in history.
    #[arg(long)]
    #[serde(skip_serializing_if = "Option::is_none")]
    agent: Option<String>,
    /// Public task summary for this run (1024 bytes). Never include secrets.
    #[arg(long)]
    #[serde(skip_serializing_if = "Option::is_none")]
    intent: Option<String>,
}

impl Declaration {
    fn checked(self) -> Result<Option<Self>> {
        for (value, limit) in [(&self.agent, 128), (&self.intent, 1024)] {
            if value.as_ref().is_some_and(|s| {
                s.trim().is_empty() || s.len() > limit || s.chars().any(char::is_control)
            }) {
                return Err(crate::AppError::error(
                    crate::ErrorReason::InvalidDeclaration,
                    format!(
                        "run declaration must be nonblank, single-line and at most {limit} bytes"
                    ),
                    None,
                )
                .into());
            }
        }
        Ok((self.agent.is_some() || self.intent.is_some()).then_some(self))
    }
}

#[derive(Serialize)]
pub(crate) struct Preview {
    pub entries: Vec<tree::Entry>,
    pub files: usize,
    pub bytes: u64,
    pub refused: usize,
    pub allow_secret: bool,
}

pub(crate) struct SavedText {
    pub version: Version,
    pub content: String,
}

#[derive(Serialize)]
pub(crate) struct TextDiffOutcome {
    pub from: Option<i64>,
    pub to: Option<i64>,
    pub path: String,
    pub kind: &'static str,
    pub old: Option<Version>,
    pub new: Option<Version>,
    pub diff: String,
}

pub(crate) struct RunOutcome {
    pub before: i64,
    pub after: i64,
    pub exit_code: i32,
    pub timed_out: bool,
    pub timeout_secs: Option<u64>,
    pub graph_warnings: Vec<i64>,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct RunFailure {
    pub phase: &'static str,
    pub before: Option<i64>,
    pub exit_code: Option<i32>,
    pub graph_warnings: Vec<i64>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub timed_out: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
}

impl RunFailure {
    fn error(&self, cause: Box<dyn std::error::Error>) -> crate::AppError {
        let app = cause.downcast_ref::<crate::AppError>();
        let kind = app.map_or(crate::ErrorKind::Generic, |e| e.kind);
        let reason = app.map_or(crate::ErrorReason::Error, |e| e.reason);
        let hint = if self.before.is_none() {
            app.and_then(|e| e.hint.clone())
        } else {
            None
        };
        let message = match (self.before, self.exit_code) {
            (Some(id), Some(code)) => format!(
                "before snapshot {id} saved, child exited {code}, after capture failed: {cause}. Inspect live outputs before retrying"
            ),
            (Some(id), None) => format!("child {} failed after snapshot {id}: {cause}", self.phase),
            _ => format!("before capture failed: {cause}"),
        };
        crate::AppError {
            kind,
            reason,
            message,
            hint,
            run: Some(self.clone()),
        }
    }
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct Config {
    #[serde(default)]
    command: Vec<String>,
    #[serde(default)]
    exclude: Vec<String>,
    #[serde(default)]
    include: Vec<String>,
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
                let packs = state.join("packs");
                if let Err(error) = DirBuilder::new().mode(0o700).create(&packs) {
                    if error.kind() != io::ErrorKind::AlreadyExists {
                        return Err(error.into());
                    }
                    tree::directory(&packs)?;
                    if fs::read_dir(&packs)?.next().is_some() {
                        return Err("existing pack directory is not empty".into());
                    }
                }
                File::from(tree::directory(&state)?).sync_all()?;
                tx.execute_batch(pack::SCHEMA)?;
                tx.execute_batch(SCHEMA)?;
                tx.execute_batch(manifest::SCHEMA)?;
                tx.pragma_update(None, "user_version", manifest::FORMAT)?;
            }
            FORMAT | PACK_FORMAT | manifest::FORMAT => {}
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

    fn catalog_path(root: &Path, create: bool) -> Result<PathBuf> {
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
        Ok(path)
    }

    fn open(root: &Path, create: bool, read_only: bool) -> Result<Self> {
        let state = root.join(tree::STATE);
        let path = Self::catalog_path(root, create)?;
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
            let page_size = db.pragma_query_value(None, "page_size", |row| sql_u64(row, 0))?;
            let limit = MAX_CATALOG / page_size;
            let actual =
                db.pragma_update_and_check(None, "max_page_count", i64::try_from(limit)?, |row| {
                    sql_u64(row, 0)
                })?;
            if actual > limit {
                return Err("pipeline catalog exceeds 4 GiB".into());
            }
        }
        let version = format(&db)?;
        if version == manifest::FORMAT {
            // Negative SQLite cache sizes are targets in KiB, per database.
            db.pragma_update(None, "cache_size", -512)?;
            if !read_only {
                db.pragma_update(None, "temp_store", "FILE")?;
            }
        }
        if !create && !matches!(version, FORMAT | PACK_FORMAT | manifest::FORMAT) {
            return Err(format!("incomplete or unsupported pipeline at {}", root.display()).into());
        }

        Ok(Self {
            root: root.to_owned(),
            merkle: version == manifest::FORMAT,
            packs: (version >= PACK_FORMAT).then(|| state.join("packs")),
            db,
        })
    }

    pub(crate) fn discover(cwd: &Path) -> Result<Self> {
        Self::open(Self::root(cwd)?, false, false)
    }

    pub(crate) fn discover_read_only(cwd: &Path) -> Result<Self> {
        Self::open(Self::root(cwd)?, false, true)
    }

    fn root(cwd: &Path) -> Result<&Path> {
        check_directory(cwd)?;
        for ancestor in cwd.ancestors() {
            if tree::marked(ancestor)? {
                return Ok(ancestor);
            }
            if tree::legacy(ancestor)? {
                return Err(format!(
                    "incompatible repository format at {}. Use a separate directory for onedp history",
                    ancestor.display()
                )
                .into());
            }
        }
        Err(crate::AppError::error(
            crate::ErrorReason::NotInitialized,
            "no pipeline found. Run onedp init in the pipeline directory",
            Some("Run onedp init in the pipeline directory.".into()),
        )
        .into())
    }

    pub(crate) fn preview(cwd: &Path, allow_secret: bool) -> Result<Preview> {
        let root = Self::root(cwd)?;
        // Even a read-only SQLite connection can create WAL sidecars.
        Self::catalog_path(root, false)?;
        let filter = load_filter(root, allow_secret)?;
        let mut budget = TreeBudget::default();
        let mut entries = Vec::new();
        let mut files = 0;
        let mut refused = 0;
        tree::scan(root, &filter, |entry, _| {
            match entry.action {
                tree::Action::Include => {
                    let size = entry.size.expect("included regular file");
                    budget.check(&entry.path, size)?;
                    budget.bytes += size;
                    files += 1;
                }
                tree::Action::Refuse => refused += 1,
                _ => {}
            }
            entries.push(entry);
            Ok(())
        })?;
        entries.sort_unstable_by(|a, b| a.path.cmp(&b.path));
        Ok(Preview {
            entries,
            files,
            bytes: budget.bytes,
            refused,
            allow_secret,
        })
    }

    pub(crate) fn graph_path(&self) -> PathBuf {
        self.root.join(tree::STATE).join("graph.sqlite3")
    }

    pub(crate) fn saved_version(&self, snapshot: i64, path: &str) -> Result<Option<Version>> {
        check_snapshot(&self.db, snapshot)?;
        lookup(&self.db, self.merkle, snapshot, path)
    }

    pub(crate) fn snapshot_files(&self, snapshot: i64) -> Result<Files> {
        check_snapshot(&self.db, snapshot)?;
        self.entries(Some(snapshot), None, None, MANIFEST_BATCH)?
            .collect()
    }

    fn entries<'a>(
        &'a self,
        id: Option<i64>,
        after: Option<&'a str>,
        limit: Option<u32>,
        batch: u32,
    ) -> Result<Entries<'a>> {
        let Some(id) = id.filter(|_| limit != Some(0)) else {
            return Ok(Box::new(std::iter::empty()));
        };
        if self.merkle {
            let cursor = manifest::Cursor::after(&self.db, id, after)?;
            return Ok(Box::new(
                cursor.take(limit.map_or(usize::MAX, |n| n as usize)),
            ));
        }
        Ok(Box::new(manifest_entries(
            &self.db,
            MANIFEST,
            Some(id),
            after,
            limit,
            batch,
        )))
    }

    pub(crate) fn manifest_root(&self, id: i64) -> Result<Option<String>> {
        if self.merkle {
            check_snapshot(&self.db, id)?;
            Ok(Some(manifest::root(&self.db, id)?))
        } else {
            Ok(None)
        }
    }

    pub(crate) fn matches_manifest(&self, id: i64, hash: &str) -> Result<bool> {
        Ok(self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM manifest_roots WHERE snapshot=?1 AND hash=?2)",
            params![id, hash],
            |r| r.get(0),
        )?)
    }

    pub(crate) fn manifest_lookup<'a>(&'a self, root: &'a str) -> manifest::Lookup<'a> {
        manifest::Lookup::new(&self.db, root)
    }

    pub(crate) fn visit_manifest(
        &self,
        id: i64,
        mut visit: impl FnMut(&str, &Version) -> Result<()>,
    ) -> Result<()> {
        for entry in self.entries(Some(id), None, None, MANIFEST_BATCH)? {
            let (path, version) = entry?;
            visit(&path, &version)?;
        }
        Ok(())
    }

    pub(crate) fn visit_manifest_changes(
        &self,
        old: i64,
        new: i64,
        visit: impl FnMut(&str, Option<&Version>, Option<&Version>) -> Result<()>,
    ) -> Result<u64> {
        manifest::diff(&self.db, old, new, "", None, visit)
    }

    pub(crate) fn snapshot_parent(&self, snapshot: i64) -> Result<Option<i64>> {
        Ok(self.db.query_row(
            "SELECT parent FROM snapshots WHERE id = ?1",
            [snapshot],
            |row| row.get(0),
        )?)
    }

    pub(crate) fn evidence_blob(&self, version: &Version) -> Result<pack::Payload<'_>> {
        pack::Payload::open(
            &self.db,
            self.packs.as_deref(),
            &version.digest,
            version.size,
        )
    }

    pub(crate) fn evidence_bytes(&self, version: &Version) -> Result<Vec<u8>> {
        let mut bytes = Vec::new();
        self.evidence_blob(version)?
            .copy_verified(&version.digest, &mut bytes)?;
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

    fn maintain_graph(&self, snapshot: i64) -> Option<i64> {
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
            Err(error) => {
                eprintln!(
                    "onedp: snapshot {snapshot} saved, graph maintenance failed: {error}. After resolving the error, run onedp graph index {snapshot}."
                );
                return Some(snapshot);
            }
        }
        None
    }

    pub(crate) fn snapshot(
        &mut self,
        message: &str,
        allow_secret: bool,
    ) -> Result<(i64, Vec<i64>)> {
        let (id, ()) = self.capture(message, None, allow_secret, |_, _, _| Ok(()))?;
        Ok((id, self.maintain_graph(id).into_iter().collect()))
    }

    fn capture<T>(
        &mut self,
        message: &str,
        run: Option<&RunEvidence>,
        allow_secret: bool,
        validate: impl FnOnce(&Connection, i64, Option<&Path>) -> Result<T>,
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
                i64::try_from(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())?,
                message,
                record
            ],
        )?;
        let id = tx.last_insert_rowid();

        let mut writer = self
            .packs
            .as_deref()
            .map(|dir| pack::Writer::begin(dir, &tx))
            .transpose()?;
        let mut stage = tempfile::tempfile_in(self.root.join(tree::STATE))?;
        let mut budget = TreeBudget::default();
        if self.merkle {
            tx.execute_batch(manifest::STAGING)?;
            tx.execute_batch("PRAGMA temp.cache_size=-128")?;
        }
        let filter = load_filter(&self.root, allow_secret)?;
        tree::visit(&self.root, &filter, |path, mut file, executable| {
            stage.set_len(0)?;
            stage.rewind()?;
            let version = budget.observe(path, &mut file, &mut stage, executable)?;
            let object = store(&tx, &mut stage, &version, writer.as_mut())?;
            if self.merkle {
                tx.prepare_cached("INSERT INTO observed VALUES(?1,?2,?3,?4)")?
                    .execute(params![
                        path,
                        object,
                        i64::try_from(version.size)?,
                        version.executable
                    ])?;
            } else {
                tx.prepare_cached(
                    "INSERT INTO files(snapshot,path,object,size,executable)
                     VALUES(?1,?2,?3,?4,?5)",
                )?
                .execute(params![
                    id,
                    path,
                    object,
                    i64::try_from(version.size)?,
                    version.executable
                ])?;
            }
            Ok(())
        })?;
        if self.merkle {
            manifest::publish(&tx, id)?;
            tx.execute_batch("DROP TABLE temp.observed")?;
        }
        if let Some(writer) = &writer {
            writer.publish(&tx)?;
        }
        let validated = validate(&tx, id, self.packs.as_deref())?;
        tx.commit()?;
        Ok((id, validated))
    }

    pub(crate) fn run(
        &mut self,
        child_stdout_to_stderr: bool,
        allow_secret: bool,
        declaration: Declaration,
        timeout_secs: Option<u64>,
        override_command: Option<Vec<String>>,
    ) -> Result<RunOutcome> {
        let mut progress = RunFailure {
            phase: "before",
            before: None,
            exit_code: None,
            graph_warnings: Vec::new(),
            timed_out: false,
            timeout_secs: None,
        };
        let declared = declaration.checked().map_err(|e| progress.error(e))?;
        if let Some(ref cmd) = override_command {
            validate_command(cmd, "command").map_err(|e| progress.error(e))?;
        }
        let (before, command) = match override_command {
            Some(cmd) => {
                let (id, ()) = self
                    .capture("Before ETL", None, allow_secret, |_, _, _| Ok(()))
                    .map_err(|e| progress.error(e))?;
                (id, cmd)
            }
            None => {
                let (id, config) = self
                    .capture("Before ETL", None, allow_secret, read_config)
                    .map_err(|e| progress.error(e))?;
                (id, config.command)
            }
        };
        progress.before = Some(before);
        progress.graph_warnings.extend(self.maintain_graph(before));
        progress.phase = "launch";
        let mut args = command.iter();
        let program = args.next().expect("validated command");
        let mut cmd = Command::new(program);
        cmd.args(args).current_dir(&self.root);
        if timeout_secs.is_some() {
            cmd.process_group(0);
            install_interrupt_handlers();
        }
        if child_stdout_to_stderr {
            let stderr = rustix::io::dup(io::stderr()).map_err(|e| progress.error(e.into()))?;
            cmd.stdout(Stdio::from(stderr));
        }
        let mut child = cmd.spawn().map_err(|e| progress.error(e.into()))?;
        let pgid = child.id();
        progress.phase = "wait";
        let (exit_code, timed_out) =
            wait_with_timeout(&mut child, pgid, timeout_secs).map_err(|e| progress.error(e))?;
        let evidence = RunEvidence {
            declared,
            before,
            command,
            exit_code,
            timed_out,
            timeout_secs: timed_out.then_some(timeout_secs).flatten(),
        };
        let message = if timed_out {
            format!("After ETL (timed out after {}s)", timeout_secs.unwrap_or(0))
        } else if exit_code == 0 {
            "After ETL".to_owned()
        } else {
            format!("After ETL (failed, exit {exit_code})")
        };
        progress.phase = "after";
        progress.exit_code = Some(exit_code);
        progress.timed_out = timed_out;
        progress.timeout_secs = timed_out.then_some(timeout_secs).flatten();
        let (after, ()) = self
            .capture(&message, Some(&evidence), allow_secret, |_, _, _| Ok(()))
            .map_err(|e| progress.error(e))?;
        progress.graph_warnings.extend(self.maintain_graph(after));
        Ok(RunOutcome {
            graph_warnings: progress.graph_warnings,
            before,
            after,
            exit_code,
            timed_out,
            timeout_secs,
        })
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
        if self.merkle {
            if let (Some(a), Some(b)) = (from, to) {
                return manifest::diff(&self.db, a, b, after, limit, |p, old, new| {
                    emit(p, old, new);
                    Ok(())
                });
            }
        }
        let mut left = self.entries(from, Some(after), None, batch_size)?;
        let scratch;
        let mut right: Entries<'_> = if to.is_some() {
            self.entries(to, Some(after), None, batch_size)?
        } else {
            scratch = working_files(&self.root)?;
            let sql = "SELECT path,digest,size,executable FROM working
                       WHERE path>?2 ORDER BY path LIMIT ?3";
            Box::new(manifest_entries(
                &scratch,
                sql,
                None,
                Some(after),
                None,
                batch_size,
            ))
        };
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

    pub(crate) fn show(
        &self,
        snapshot: i64,
        path: &str,
        max_bytes: u64,
        allow_secret: bool,
    ) -> Result<SavedText> {
        validate_text_request(path, max_bytes, allow_secret)?;
        check_snapshot(&self.db, snapshot)?;
        let version = lookup(&self.db, self.merkle, snapshot, path)?.ok_or_else(|| {
            crate::AppError::error(
                crate::ErrorReason::FileNotFound,
                format!("path {path:?} not found in snapshot {snapshot}"),
                Some(format!("Run onedp lineage {snapshot} to list saved paths.")),
            )
        })?;
        self.read_verified_text(path, version, max_bytes)
    }

    pub(crate) fn diff_text(
        &self,
        from: Option<i64>,
        to: Option<i64>,
        path: &str,
        max_bytes: u64,
        allow_secret: bool,
    ) -> Result<TextDiffOutcome> {
        validate_text_request(path, max_bytes, allow_secret)?;
        for id in [from, to].into_iter().flatten() {
            check_snapshot(&self.db, id)?;
        }
        let old = match from {
            Some(id) => match lookup(&self.db, self.merkle, id, path)? {
                Some(version) => Some(self.read_verified_text(path, version, max_bytes)?),
                None => None,
            },
            None => None,
        };
        let new = match to {
            Some(id) => match lookup(&self.db, self.merkle, id, path)? {
                Some(version) => Some(self.read_verified_text(path, version, max_bytes)?),
                None => None,
            },
            None => self.read_working_text(path, max_bytes)?,
        };
        if old.is_none() && new.is_none() {
            let hint = from.map(|id| format!("Run onedp lineage {id} to list saved paths."));
            return Err(crate::AppError::error(
                crate::ErrorReason::FileNotFound,
                format!("path {path:?} not found in either compared side"),
                hint,
            )
            .into());
        }
        let (kind, old_label, new_label, old_text, new_text) = match (&old, &new) {
            (None, Some(n)) => (
                "added",
                "/dev/null".to_owned(),
                format!("b/{path}"),
                "",
                n.content.as_str(),
            ),
            (Some(o), None) => (
                "deleted",
                format!("a/{path}"),
                "/dev/null".to_owned(),
                o.content.as_str(),
                "",
            ),
            (Some(o), Some(n)) if o.version == n.version => (
                "unchanged",
                format!("a/{path}"),
                format!("b/{path}"),
                o.content.as_str(),
                n.content.as_str(),
            ),
            (Some(o), Some(n)) => (
                "modified",
                format!("a/{path}"),
                format!("b/{path}"),
                o.content.as_str(),
                n.content.as_str(),
            ),
            (None, None) => unreachable!(),
        };
        let diff = if kind == "unchanged" {
            String::new()
        } else {
            crate::textdiff::unified_diff(&old_label, &new_label, old_text, new_text, 3)
        };
        Ok(TextDiffOutcome {
            from,
            to,
            path: path.to_owned(),
            kind,
            old: old.map(|s| s.version),
            new: new.map(|s| s.version),
            diff,
        })
    }

    fn read_verified_text(
        &self,
        path: &str,
        version: Version,
        max_bytes: u64,
    ) -> Result<SavedText> {
        if version.size > max_bytes {
            return Err(crate::AppError::error(
                crate::ErrorReason::FileTooLarge,
                format!(
                    "path {path:?} ({} bytes) exceeds text limit of {max_bytes} bytes",
                    version.size
                ),
                Some(if version.size > HARD_TEXT_MAX_BYTES {
                    "Restore the file to a fresh path outside the pipeline.".into()
                } else {
                    format!(
                        "Pass --max-bytes {} (up to {HARD_TEXT_MAX_BYTES}) or use onedp restore.",
                        version.size.min(HARD_TEXT_MAX_BYTES)
                    )
                }),
            )
            .into());
        }
        let mut bytes = Vec::with_capacity(usize::try_from(version.size)?);
        self.evidence_blob(&version)?
            .copy_verified(&version.digest, &mut bytes)?;
        let content = decode_utf8_text(path, bytes)?;
        Ok(SavedText { version, content })
    }

    fn read_working_text(&self, path: &str, max_bytes: u64) -> Result<Option<SavedText>> {
        let Some(file) = tree::open_working_file(&self.root, path)? else {
            return Ok(None);
        };
        let fmeta = file.metadata()?;
        if !fmeta.is_file() {
            return Ok(None);
        }
        if fmeta.len() > max_bytes {
            return Err(crate::AppError::error(
                crate::ErrorReason::FileTooLarge,
                format!("path {path:?} ({} bytes) exceeds text limit of {max_bytes} bytes", fmeta.len()),
                Some(if fmeta.len() > HARD_TEXT_MAX_BYTES {
                    "Inspect the working file directly.".into()
                } else {
                    format!(
                        "Pass --max-bytes {} (up to {HARD_TEXT_MAX_BYTES}) or inspect the file directly.",
                        fmeta.len().min(HARD_TEXT_MAX_BYTES)
                    )
                }),
            )
            .into());
        }
        let mut bytes = Vec::new();
        file.take(max_bytes + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > max_bytes {
            return Err(crate::AppError::error(
                crate::ErrorReason::FileTooLarge,
                format!("path {path:?} exceeds text limit of {max_bytes} bytes"),
                None,
            )
            .into());
        }
        let mut hash = Sha256::new();
        hash.update(&bytes);
        let version = Version {
            digest: hex::encode(hash.finalize()),
            size: bytes.len() as u64,
            executable: fmeta.permissions().mode() & 0o111 != 0,
        };
        let content = decode_utf8_text(path, bytes)?;
        Ok(Some(SavedText { version, content }))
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

    pub(crate) fn record(&self, id: i64) -> Result<Snapshot> {
        let mut query = self
            .db
            .prepare("SELECT id, parent, created_at, message, run FROM snapshots WHERE id = ?1")?;
        let mut rows = query.query([id])?;
        snapshot(rows.next()?.ok_or_else(|| {
            crate::AppError::error(
                crate::ErrorReason::SnapshotNotFound,
                format!("unknown snapshot {id}"),
                Some("Run onedp log to list available snapshot IDs.".into()),
            )
        })?)
    }

    pub(crate) fn lineage(
        &self,
        id: Option<i64>,
        after: &str,
        limit: Option<u32>,
        mut out: impl Write,
    ) -> Result<()> {
        let id = self.require_snapshot(id)?;
        let record = self.record(id)?;
        write!(out, "{{\"schema_version\":{FORMAT},\"snapshot\":")?;
        serde_json::to_writer_pretty(&mut out, &record)?;
        write!(out, ",\"files\":{{")?;
        for (i, item) in self
            .entries(Some(id), Some(after), limit, MANIFEST_BATCH)?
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
        id.or(head(&self.db)?).ok_or_else(|| {
            crate::AppError::error(
                crate::ErrorReason::NoSnapshots,
                "no snapshots yet",
                Some("Run onedp snapshot to create the first snapshot.".into()),
            )
            .into()
        })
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
            return Err(crate::AppError::error(
                crate::ErrorReason::DestinationExists,
                format!(
                    "restore destination already exists: {}",
                    destination.display()
                ),
                Some("Choose a new path with --to <path>.".into()),
            )
            .into());
        }

        // Stage beside the target so publication is one no-replace rename.
        check_snapshot(&self.db, id)?;
        if let Some(path) = path {
            if !tree::valid_path(path) {
                return Err(crate::AppError::error(
                    crate::ErrorReason::InvalidPath,
                    format!("invalid snapshot path {path:?}"),
                    None,
                )
                .into());
            }
            let version = lookup(&self.db, self.merkle, id, path)?.ok_or_else(|| {
                crate::AppError::error(
                    crate::ErrorReason::FileNotFound,
                    format!("path {path:?} not found in snapshot {id}"),
                    Some(format!("Run onedp lineage {id} to list saved paths.")),
                )
            })?;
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
        for item in self.entries(Some(id), None, None, MANIFEST_BATCH)? {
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
        self.evidence_blob(version)?
            .copy_verified(&version.digest, &mut file)
            .map_err(|e| format!("restore {path:?}: {e}"))?;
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
            return Err(crate::AppError::error(
                crate::ErrorReason::ReservedPath,
                "restore destination is reserved",
                None,
            )
            .into());
        }
        let parent = path
            .parent()
            .filter(|dir| !dir.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let parent = parent.canonicalize()?;
        check_directory(&parent)?;
        for ancestor in parent.ancestors() {
            if tree::marked(ancestor)? || tree::legacy(ancestor)? {
                return Err(crate::AppError::error(
                    crate::ErrorReason::RestoreInsidePipeline,
                    "choose a restore destination outside initialized repositories",
                    Some(
                        "Choose a destination outside any initialized pipeline with --to <path>."
                            .into(),
                    ),
                )
                .into());
            }
        }
        let destination = parent.join(name);
        Ok((parent, destination))
    }
}

fn validate_text_request(path: &str, max_bytes: u64, allow_secret: bool) -> Result<()> {
    if max_bytes == 0 || max_bytes > HARD_TEXT_MAX_BYTES {
        return Err(crate::AppError::usage(format!(
            "--max-bytes must be between 1 and {HARD_TEXT_MAX_BYTES}"
        ))
        .into());
    }
    if !tree::valid_path(path) {
        return Err(crate::AppError::error(
            crate::ErrorReason::InvalidPath,
            format!("invalid snapshot path {path:?}"),
            None,
        )
        .into());
    }
    if !allow_secret && tree::is_likely_secret(path) {
        return Err(crate::AppError::refused(
            crate::ErrorReason::LikelySecret,
            format!("refusing to display likely secret {path:?}"),
            Some("Remove likely secrets from capture or inspect the file outside onedp.".into()),
        )
        .into());
    }
    Ok(())
}

fn decode_utf8_text(path: &str, bytes: Vec<u8>) -> Result<String> {
    if bytes.contains(&0) {
        return Err(crate::AppError::error(
            crate::ErrorReason::BinaryFile,
            format!("path {path:?} appears to be binary"),
            Some("Use onedp restore to export binary files.".into()),
        )
        .into());
    }
    String::from_utf8(bytes).map_err(|_| {
        crate::AppError::error(
            crate::ErrorReason::BinaryFile,
            format!("path {path:?} is not valid UTF-8 text"),
            Some("Use onedp restore to export binary files.".into()),
        )
        .into()
    })
}

fn check_directory(path: &Path) -> Result<()> {
    if path
        .ancestors()
        .filter_map(Path::file_name)
        .filter_map(OsStr::to_str)
        .any(tree::reserved)
    {
        return Err(crate::AppError::error(
            crate::ErrorReason::ReservedPath,
            "pipeline commands cannot run inside .onedp or .git",
            None,
        )
        .into());
    }
    Ok(())
}

fn create_config(root: &Path) -> Result<()> {
    let path = root.join(tree::CONFIG);
    match path.symlink_metadata() {
        Ok(metadata) if metadata.is_file() => return Ok(()),
        Ok(_) => {
            return Err(crate::AppError::error(
                crate::ErrorReason::InvalidConfig,
                "onedp.json must be a regular file",
                None,
            )
            .into())
        }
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
        created_at: sql_u64(row, 2)?,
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
        return Err(crate::AppError::error(
            crate::ErrorReason::SnapshotNotFound,
            format!("unknown snapshot {id}"),
            Some("Run onedp log to list available snapshot IDs.".into()),
        )
        .into());
    }
    Ok(())
}

fn lookup(db: &Connection, merkle: bool, id: i64, path: &str) -> Result<Option<Version>> {
    if merkle {
        return manifest::lookup(db, id, path);
    }
    let sql = "SELECT f.path,o.digest,f.size,f.executable FROM files f
               LEFT JOIN objects o ON f.object=o.id WHERE f.snapshot=?1 AND f.path=?2";
    Ok(db
        .query_row(sql, params![id, path], entry)
        .optional()?
        .map(|(_, v)| v))
}

fn working_files(root: &Path) -> Result<Connection> {
    let mut db = Connection::open("")?;
    let tx = db.transaction()?;
    tx.execute_batch("CREATE TABLE working(path TEXT PRIMARY KEY, digest TEXT, size INTEGER, executable INTEGER) WITHOUT ROWID")?;
    let mut budget = TreeBudget::default();
    // Live comparisons hash selected paths without saving their contents.
    let filter = load_filter(root, true)?;
    tree::visit(root, &filter, |path, mut file, executable| {
        let v = budget.observe(path, &mut file, &mut io::sink(), executable)?;
        tx.prepare_cached("INSERT INTO working VALUES (?1,?2,?3,?4)")?
            .execute(params![
                path,
                v.digest,
                i64::try_from(v.size)?,
                v.executable
            ])?;
        Ok(())
    })?;
    tx.commit()?;
    Ok(db)
}

fn load_filter(root: &Path, allow_secrets: bool) -> Result<tree::Filter> {
    let mut filter = tree::Filter {
        allow_secrets,
        ..Default::default()
    };
    let path = root.join(tree::CONFIG);
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(
            rustix::fs::OFlags::NOFOLLOW.bits() as i32 | rustix::fs::OFlags::NONBLOCK.bits() as i32,
        )
        .open(&path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(filter),
        Err(error) => return Err(error.into()),
    };
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Ok(filter);
    }
    if meta.len() > MAX_CONFIG {
        return Err(crate::AppError::error(
            crate::ErrorReason::SizeLimit,
            "onedp.json exceeds 64 KiB",
            None,
        )
        .into());
    }
    let mut text = Vec::new();
    file.take(MAX_CONFIG + 1).read_to_end(&mut text)?;
    if text.len() as u64 > MAX_CONFIG {
        return Err(crate::AppError::error(
            crate::ErrorReason::SizeLimit,
            "onedp.json exceeds 64 KiB",
            None,
        )
        .into());
    }
    let config: Config = parse_config(&text)?;
    filter.exclude = config.exclude;
    filter.include = config.include;
    Ok(filter)
}

fn parse_config(text: &[u8]) -> Result<Config> {
    // Serde diagnostics can quote an unknown key or an invalid field value.
    serde_json::from_slice(text).map_err(|error| {
        crate::AppError::error(
            crate::ErrorReason::InvalidConfig,
            format!(
                "invalid onedp.json at line {}, column {}",
                error.line(),
                error.column()
            ),
            None,
        )
        .into()
    })
}

fn read_config(db: &Connection, id: i64, packs: Option<&Path>) -> Result<Config> {
    let Version { size, digest, .. } =
        lookup(db, format(db)? == manifest::FORMAT, id, tree::CONFIG)?.ok_or_else(|| {
            crate::AppError::error(
                crate::ErrorReason::InvalidConfig,
                "onedp.json must be a regular file in the pipeline",
                None,
            )
        })?;
    if size > MAX_CONFIG {
        return Err(crate::AppError::error(
            crate::ErrorReason::SizeLimit,
            "onedp.json exceeds 64 KiB",
            None,
        )
        .into());
    }
    let mut text = Vec::new();
    pack::Payload::open(db, packs, &digest, size)?.copy_verified(&digest, &mut text)?;
    let config: Config = parse_config(&text)?;
    if config.command.first().is_none_or(String::is_empty) {
        return Err(crate::AppError::error(
            crate::ErrorReason::MissingCommand,
            "set onedp.json command to an executable followed by its arguments",
            Some("Set command in onedp.json to an executable and its arguments.".into()),
        )
        .into());
    }
    if config.command.iter().any(|arg| arg.contains('\0')) {
        return Err(crate::AppError::error(
            crate::ErrorReason::InvalidConfig,
            "onedp.json command contains an invalid argument",
            Some("Remove NUL bytes from the command arguments in onedp.json.".into()),
        )
        .into());
    }
    Ok(config)
}

fn validate_command(command: &[String], label: &str) -> Result<()> {
    if command.first().is_none_or(String::is_empty) {
        return Err(crate::AppError::error(
            crate::ErrorReason::MissingCommand,
            format!("set {label} to an executable followed by its arguments"),
            Some("Pass an executable and its arguments after --.".into()),
        )
        .into());
    }
    if command.iter().any(|arg| arg.contains('\0')) {
        return Err(crate::AppError::error(
            crate::ErrorReason::InvalidConfig,
            format!("{label} contains an invalid argument"),
            Some("Remove NUL bytes from the command arguments after --.".into()),
        )
        .into());
    }
    Ok(())
}

const MAX_TIMEOUT_SECS: u64 = 7 * 24 * 60 * 60;
static INTERRUPTED: AtomicI32 = AtomicI32::new(0);

extern "C" fn note_interrupt(sig: libc::c_int) {
    INTERRUPTED.store(sig, Ordering::SeqCst);
}

fn install_interrupt_handlers() {
    INTERRUPTED.store(0, Ordering::SeqCst);
    // SAFETY: the handler only stores an atomic flag.
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = note_interrupt as *const () as usize;
        action.sa_flags = libc::SA_RESTART;
        libc::sigemptyset(&mut action.sa_mask);
        libc::sigaction(libc::SIGINT, &action, std::ptr::null_mut());
        libc::sigaction(libc::SIGTERM, &action, std::ptr::null_mut());
    }
}

fn signal_process_group(pgid: u32, signal: rustix::process::Signal) {
    if let Some(pid) = i32::try_from(pgid)
        .ok()
        .and_then(rustix::process::Pid::from_raw)
    {
        let _ = rustix::process::kill_process_group(pid, signal);
    }
}

fn stop_process_group(child: &mut std::process::Child, pgid: u32) -> Result<()> {
    signal_process_group(pgid, rustix::process::Signal::TERM);
    let grace_end = Instant::now() + Duration::from_millis(500);
    let mut reaped = false;
    while Instant::now() < grace_end {
        if child.try_wait()?.is_some() {
            reaped = true;
            break;
        }
        thread::sleep(Duration::from_millis(25));
    }
    signal_process_group(pgid, rustix::process::Signal::KILL);
    if !reaped {
        let _ = child.wait();
    }
    Ok(())
}

fn wait_with_timeout(
    child: &mut std::process::Child,
    pgid: u32,
    timeout_secs: Option<u64>,
) -> Result<(i32, bool)> {
    const TIMEOUT_EXIT_CODE: i32 = 124;
    let Some(secs) = timeout_secs else {
        let status = child.wait()?;
        let exit_code = status
            .code()
            .or_else(|| status.signal().map(|sig| 128 + sig))
            .unwrap_or(1);
        return Ok((exit_code, false));
    };
    if secs > MAX_TIMEOUT_SECS {
        return Err(format!("--timeout must be at most {MAX_TIMEOUT_SECS} seconds").into());
    }
    let deadline = Instant::now()
        .checked_add(Duration::from_secs(secs))
        .ok_or("--timeout is too large")?;
    loop {
        let interrupted = INTERRUPTED.load(Ordering::SeqCst);
        if interrupted != 0 {
            stop_process_group(child, pgid)?;
            return Ok((128 + interrupted, false));
        }
        if let Some(status) = child.try_wait()? {
            let exit_code = status
                .code()
                .or_else(|| status.signal().map(|sig| 128 + sig))
                .unwrap_or(1);
            return Ok((exit_code, false));
        }
        if Instant::now() >= deadline {
            stop_process_group(child, pgid)?;
            return Ok((TIMEOUT_EXIT_CODE, true));
        }
        thread::sleep(Duration::from_millis(25));
    }
}

fn store(
    db: &Connection,
    staged: &mut File,
    version: &Version,
    writer: Option<&mut pack::Writer>,
) -> Result<i64> {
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

    staged.rewind()?;
    if let Some(writer) = writer {
        return writer.append(db, staged, &version.digest, version.size);
    }
    db.execute(
        "INSERT INTO objects (digest, content) VALUES (?1, ?2)",
        params![version.digest, ZeroBlob(version.size)],
    )?;
    let id = db.last_insert_rowid();
    let mut blob = db.blob_open(MAIN_DB, "objects", "content", id, false)?;
    io::copy(staged, &mut blob)?;
    Ok(id)
}

#[derive(Default)]
struct TreeBudget {
    bytes: u64,
}

impl TreeBudget {
    fn check(&self, path: &str, size: u64) -> Result<u64> {
        if size > MAX_FILE {
            return Err(crate::AppError::error(
                crate::ErrorReason::SizeLimit,
                format!("{path:?} ({size} bytes) exceeds 256 MiB per-file storage limit"),
                None,
            )
            .into());
        }
        if size > MAX_TREE - self.bytes {
            return Err(crate::AppError::error(
                crate::ErrorReason::SizeLimit,
                format!("{path:?} ({size} bytes) exceeds 1 GiB tree storage limit"),
                None,
            )
            .into());
        }
        Ok(MAX_FILE.min(MAX_TREE - self.bytes))
    }

    fn observe(
        &mut self,
        path: &str,
        file: &mut File,
        output: &mut impl Write,
        executable: bool,
    ) -> Result<Version> {
        let limit = self.check(path, file.metadata()?.len())?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_temporary_sort_rolls_back_and_retries() -> Result<()> {
        let scratch = tempfile::tempdir()?;
        let root = scratch.path().canonicalize()?;
        Pipeline::init(&root, Some(false))?;
        let mut pipeline = Pipeline::discover(&root)?;
        let (first, _) = pipeline.snapshot("before", false)?;
        let original = pipeline.snapshot_files(first)?;
        for i in 0..160 {
            let name = format!("{i:03}-{}", "x".repeat(100));
            fs::write(scratch.path().join(name), i.to_string())?;
        }
        // Limit only the disposable database to force SQLITE_FULL during capture.
        pipeline
            .db
            .pragma_update(Some("temp"), "max_page_count", 3)?;
        let error = pipeline.snapshot("full sort", false).unwrap_err();
        assert!(matches!(
            error.downcast_ref::<rusqlite::Error>(),
            Some(rusqlite::Error::SqliteFailure(e,_)) if e.code == rusqlite::ErrorCode::DiskFull
        ));
        assert_eq!(pipeline.head()?, Some(first));
        assert!(pipeline.snapshot_files(first)? == original);
        pipeline
            .db
            .pragma_update(Some("temp"), "max_page_count", 1024)?;
        let (next, _) = pipeline.snapshot("retry", false)?;
        assert_eq!(next, first + 1);
        assert_eq!(pipeline.snapshot_files(next)?.len(), original.len() + 160);
        Ok(())
    }
}
