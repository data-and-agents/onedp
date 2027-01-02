use clap::{Parser, Subcommand};
use pipeline::{Pipeline, Version};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    env, fmt, fs,
    io::{self, IsTerminal, Write},
    path::PathBuf,
    process::ExitCode,
};

mod graph;
mod manifest;
mod pack;
mod pipeline;
mod textdiff;
mod tree;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const JSON_SCHEMA_VERSION: u32 = 1;
const BUNDLED_SKILL: &str = include_str!("../skills/onedp/SKILL.md");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum ErrorKind {
    Generic,
    Usage,
    Refused,
}

impl ErrorKind {
    fn exit_code(self) -> u8 {
        match self {
            Self::Generic => 1,
            Self::Usage => 2,
            Self::Refused => 3,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Generic => "error",
            Self::Usage => "usage",
            Self::Refused => "refused",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum ErrorReason {
    Error,
    InvalidUsage,
    NotInitialized,
    NoSnapshots,
    SnapshotNotFound,
    FileNotFound,
    DestinationExists,
    RestoreInsidePipeline,
    LikelySecret,
    InvalidConfig,
    MissingCommand,
    InvalidPath,
    ReservedPath,
    SizeLimit,
    InvalidDeclaration,
    BinaryFile,
    FileTooLarge,
}

impl ErrorReason {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::InvalidUsage => "invalid_usage",
            Self::NotInitialized => "not_initialized",
            Self::NoSnapshots => "no_snapshots",
            Self::SnapshotNotFound => "snapshot_not_found",
            Self::FileNotFound => "file_not_found",
            Self::DestinationExists => "destination_exists",
            Self::RestoreInsidePipeline => "restore_inside_pipeline",
            Self::LikelySecret => "likely_secret",
            Self::InvalidConfig => "invalid_config",
            Self::MissingCommand => "missing_command",
            Self::InvalidPath => "invalid_path",
            Self::ReservedPath => "reserved_path",
            Self::SizeLimit => "size_limit",
            Self::InvalidDeclaration => "invalid_declaration",
            Self::BinaryFile => "binary_file",
            Self::FileTooLarge => "file_too_large",
        }
    }
}

#[derive(Debug)]
pub(crate) struct AppError {
    pub kind: ErrorKind,
    pub reason: ErrorReason,
    pub message: String,
    pub hint: Option<String>,
    pub run: Option<pipeline::RunFailure>,
}

#[allow(dead_code)]
impl AppError {
    pub(crate) fn error(
        reason: ErrorReason,
        message: impl Into<String>,
        hint: Option<String>,
    ) -> Self {
        Self {
            kind: ErrorKind::Generic,
            reason,
            message: message.into(),
            hint,
            run: None,
        }
    }

    pub(crate) fn usage(message: impl Into<String>) -> Self {
        Self {
            kind: ErrorKind::Usage,
            reason: ErrorReason::InvalidUsage,
            message: message.into(),
            hint: None,
            run: None,
        }
    }

    pub(crate) fn refused(
        reason: ErrorReason,
        message: impl Into<String>,
        hint: Option<String>,
    ) -> Self {
        Self {
            kind: ErrorKind::Refused,
            reason,
            message: message.into(),
            hint,
            run: None,
        }
    }
}

impl fmt::Display for AppError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for AppError {}

#[derive(Parser)]
#[command(version, about = "Save, compare, and restore local pipeline snapshots")]
struct Cli {
    /// Emit machine-readable JSON on stdout.
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Initialize one pipeline in the current directory.
    Init {
        /// Maintain the local graph automatically after saving snapshots.
        #[arg(long, conflicts_with = "no_graph")]
        graph: bool,
        /// Disable automatic graph maintenance for this pipeline.
        #[arg(long)]
        no_graph: bool,
    },
    /// Explain capture choices and check file sizes without saving or running anything.
    Preview {
        /// Simulate allowing likely secrets for this preview only.
        #[arg(long)]
        allow_secret: bool,
        /// Start strictly after this logical path (in UTF-8 byte order).
        #[arg(long, default_value = "")]
        after: String,
        /// Maximum number of entries to print. Omit to return every entry. Refusals are never hidden.
        #[arg(long, conflicts_with = "all")]
        limit: Option<u32>,
        /// Print all preview entries.
        #[arg(long)]
        all: bool,
    },
    /// Save the current pipeline files and update the graph if enabled.
    Snapshot {
        #[arg(short, long, default_value = "Snapshot")]
        message: String,
        /// Allow snapshotting files that match the built-in secret deny list.
        #[arg(long)]
        allow_secret: bool,
    },
    /// List changes since the latest snapshot.
    Status {
        #[command(flatten)]
        page: OutputPage,
    },
    /// List recent snapshots, newest first.
    Log {
        #[arg(short = 'n', long, default_value_t = 20)]
        limit: u32,
    },
    /// Print verified UTF-8 text of one file from a snapshot.
    Show {
        /// Snapshot number.
        snapshot: i64,
        /// Pipeline-relative logical path.
        path: String,
        /// Maximum file size in bytes (up to 1048576).
        #[arg(long, default_value_t = pipeline::DEFAULT_TEXT_MAX_BYTES)]
        max_bytes: u64,
        /// Allow reading files that match the built-in secret deny list.
        #[arg(long)]
        allow_secret: bool,
    },
    /// Compare two snapshots, or compare the latest snapshot with current files.
    Diff {
        from: Option<i64>,
        to: Option<i64>,
        #[command(flatten)]
        page: OutputPage,
        /// Emit a size-capped unified text diff for one file (requires --path).
        #[arg(long, requires = "path")]
        text: bool,
        /// Pipeline-relative file path to diff when using --text.
        #[arg(long, requires = "text")]
        path: Option<String>,
        /// Maximum file size in bytes for --text (up to 1048576).
        #[arg(long, default_value_t = pipeline::DEFAULT_TEXT_MAX_BYTES)]
        max_bytes: u64,
        /// Allow reading files that match the built-in secret deny list.
        #[arg(long)]
        allow_secret: bool,
    },
    /// Export a snapshot, or recover one file, to a new destination.
    Restore {
        /// Snapshot number. Defaults to the latest.
        snapshot: Option<i64>,
        /// Recover this exact pipeline-relative path into the file named by --to.
        #[arg(long, requires = "to")]
        path: Option<String>,
        /// New file with --path, or a new directory for a full restore.
        #[arg(long)]
        to: Option<PathBuf>,
    },
    /// Show the files, parent, and recorded ETL evidence for a snapshot.
    Lineage {
        #[command(flatten)]
        page: Page,
        /// Snapshot number. Defaults to the latest.
        snapshot: Option<i64>,
    },
    /// Index and query snapshot evidence.
    #[command(subcommand)]
    Graph(graph::Command),
    /// Run the command in onedp.json, or a one-off command after `--`, with your permissions.
    Run {
        #[command(flatten)]
        declaration: pipeline::Declaration,
        /// Allow snapshotting files that match the built-in secret deny list.
        #[arg(long)]
        allow_secret: bool,
        /// Stop the child process group after this many seconds and still capture an after snapshot.
        #[arg(long, value_name = "SECONDS")]
        timeout: Option<u64>,
        /// One-off command to run instead of onedp.json command (pass after `--`).
        #[arg(last = true)]
        command: Vec<String>,
    },
    /// Manage the bundled onedp agent skill.
    #[command(subcommand)]
    Skill(SkillCommand),
}

#[derive(Subcommand)]
enum SkillCommand {
    /// Install the bundled SKILL.md for coding agents.
    Install {
        /// Destination directory (defaults to ~/.agents/skills/onedp).
        #[arg(long)]
        dir: Option<PathBuf>,
        /// Overwrite an existing differing SKILL.md.
        #[arg(long)]
        force: bool,
    },
}

#[derive(clap::Args)]
struct Page {
    /// Start strictly after this logical path (in UTF-8 byte order).
    #[arg(long, default_value = "")]
    after: String,
    /// Maximum number of entries to print.
    #[arg(long)]
    limit: Option<u32>,
}

#[derive(clap::Args)]
struct OutputPage {
    /// Start strictly after this logical path (in UTF-8 byte order).
    #[arg(long, default_value = "")]
    after: String,
    /// Maximum number of entries to print. Omit to return every entry.
    #[arg(long, conflicts_with = "all")]
    limit: Option<u32>,
    /// Print all entries without the default cap.
    #[arg(long)]
    all: bool,
}

impl OutputPage {
    fn effective_limit(&self) -> Option<u32> {
        if self.all {
            None
        } else {
            self.limit
        }
    }
}

#[derive(Serialize)]
struct Envelope<T: Serialize> {
    schema_version: u32,
    #[serde(flatten)]
    body: T,
}

#[derive(Serialize)]
struct Change {
    kind: &'static str,
    path: String,
    old: Option<Version>,
    new: Option<Version>,
}

fn write_json(out: &mut impl Write, body: impl Serialize) -> Result<()> {
    serde_json::to_writer(
        &mut *out,
        &Envelope {
            schema_version: JSON_SCHEMA_VERSION,
            body,
        },
    )?;
    writeln!(out)?;
    Ok(())
}

fn reject_zero_limit(limit: Option<u32>) -> Result<()> {
    if limit == Some(0) {
        return Err(AppError::usage("--limit must be at least 1").into());
    }
    Ok(())
}

fn execute(command: Command, json: bool) -> Result<ExitCode> {
    let cwd = env::current_dir()?.canonicalize()?;
    let mut out = io::stdout().lock();

    if let Command::Skill(SkillCommand::Install { dir, force }) = command {
        let installed = install_skill(dir, force)?;
        if json {
            write_json(&mut out, &installed)?;
        } else {
            let verb = match installed.status {
                "installed" => "Installed",
                "updated" => "Updated",
                _ => "Already up to date:",
            };
            writeln!(out, "{verb} {}", installed.path.display())?;
        }
        return Ok(ExitCode::SUCCESS);
    }

    if let Command::Init { graph, no_graph } = command {
        let maintenance = if graph || no_graph { Some(graph) } else { None };
        Pipeline::init(&cwd, maintenance)?;
        if json {
            write_json(&mut out, serde_json::json!({ "root": cwd }))?;
        } else {
            writeln!(out, "Initialized {}", cwd.display())?;
        }
        return Ok(ExitCode::SUCCESS);
    }

    if let Command::Preview {
        allow_secret,
        after,
        limit,
        all,
    } = command
    {
        reject_zero_limit(limit)?;
        let mut preview = Pipeline::preview(&cwd, allow_secret)?;
        let total_entries = preview.entries.len();
        let config_include_refusal = preview
            .entries
            .iter()
            .any(|entry| entry.action == tree::Action::Refuse && entry.reason == "config_include");
        preview
            .entries
            .retain(|entry| entry.path.as_str() > after.as_str());
        let candidates = preview.entries.len();
        let cap = if all { None } else { limit.map(|n| n as usize) };
        let mut next_after = None;
        let truncated = if let Some(cap) = cap {
            if candidates > cap && cap > 0 {
                let window_end = preview.entries[cap - 1].path.clone();
                let mut kept = Vec::new();
                for (index, entry) in preview.entries.into_iter().enumerate() {
                    if index < cap || entry.action == tree::Action::Refuse {
                        kept.push(entry);
                    }
                }
                let truncated = kept.len() < candidates;
                preview.entries = kept;
                next_after = Some(window_end);
                truncated
            } else if cap == 0 && candidates > 0 {
                let kept: Vec<_> = preview
                    .entries
                    .into_iter()
                    .filter(|entry| entry.action == tree::Action::Refuse)
                    .collect();
                let truncated = kept.len() < candidates;
                preview.entries = kept;
                truncated
            } else {
                false
            }
        } else {
            false
        };
        if json {
            let mut body = serde_json::json!({
                "entries": preview.entries,
                "files": preview.files,
                "bytes": preview.bytes,
                "refused": preview.refused,
                "allow_secret": preview.allow_secret,
                "total_entries": total_entries,
                "truncated": truncated,
            });
            if truncated {
                if let Some(next_after) = next_after {
                    body["next_after"] = serde_json::json!(next_after);
                }
            }
            write_json(&mut out, body)?;
        } else {
            for entry in &preview.entries {
                let action = match entry.action {
                    tree::Action::Include => "include",
                    tree::Action::Exclude => "exclude",
                    tree::Action::Prune => "prune",
                    tree::Action::Refuse => "refuse",
                };
                write!(out, "{action}	{:?}	{}", entry.path, entry.reason)?;
                if let Some(size) = entry.size {
                    write!(out, "	{size} bytes")?;
                }
                if entry.likely_secret {
                    write!(out, "	likely secret")?;
                }
                writeln!(out)?;
            }
            writeln!(
                out,
                "{} files, {} bytes, {} refused",
                preview.files, preview.bytes, preview.refused
            )?;
            if truncated {
                let _ = writeln!(
                    io::stderr(),
                    "onedp: showing {} of {} preview entries (pass --all for all entries)",
                    preview.entries.len(),
                    total_entries
                );
            }
        }
        if preview.refused != 0 {
            return Err(AppError::refused(
                ErrorReason::LikelySecret,
                "capture would refuse likely secrets; review the preview and remove them from capture",
                Some(
                    if config_include_refusal
                    {
                        "Inspect the winning include in onedp.json or move the file outside the pipeline.".into()
                    } else {
                        "Add secret paths to .onedpignore or move them outside the pipeline.".into()
                    },
                ),
            )
            .into());
        }
        return Ok(ExitCode::SUCCESS);
    }

    if let Command::Graph(command) = command {
        if json && matches!(&command,graph::Command::Trace(selection) if selection.human) {
            return Err(AppError::usage("--human cannot be used with --json").into());
        }
        drop(out);
        let pipeline = Pipeline::discover_read_only(&cwd)?;
        graph::execute(&pipeline, command)?;
        return Ok(ExitCode::SUCCESS);
    }
    let mut pipeline = Pipeline::discover(&cwd)?;
    match command {
        Command::Init { .. } | Command::Graph(_) | Command::Preview { .. } | Command::Skill(_) => {
            unreachable!()
        }
        Command::Snapshot {
            message,
            allow_secret,
        } => {
            let (id, warnings) = pipeline.snapshot(&message, allow_secret)?;
            if json {
                write_json(
                    &mut out,
                    serde_json::json!({ "snapshot": id, "graph_warnings": warnings }),
                )?;
            } else {
                writeln!(out, "{id}")?;
            }
        }
        Command::Status { page } => {
            reject_zero_limit(page.limit)?;
            let head = pipeline.head()?;
            let cap = page.effective_limit();
            let mut total: u64 = 0;
            let mut after_total: u64 = 0;
            let mut changes = Vec::new();
            let mut last_path: Option<String> = None;
            pipeline.diff(head, None, "", None, |p, a, b| {
                total += 1;
                if p > page.after.as_str() {
                    after_total += 1;
                    if cap.is_none_or(|n| (changes.len() as u32) < n) {
                        last_path = Some(p.to_owned());
                        changes.push(record_change(p, a, b));
                    }
                }
            })?;
            let truncated = (changes.len() as u64) < after_total;
            if json {
                let mut body = serde_json::json!({
                    "head": head,
                    "clean": total == 0,
                    "total": total,
                    "truncated": truncated,
                    "changes": changes,
                });
                if truncated {
                    if let Some(next_after) = last_path {
                        body["next_after"] = serde_json::json!(next_after);
                    }
                }
                write_json(&mut out, body)?;
            } else {
                match head {
                    Some(id) => writeln!(out, "Snapshot {id}")?,
                    None => writeln!(out, "No snapshots")?,
                }
                for change in &changes {
                    write_change(
                        &mut out,
                        &change.path,
                        change.old.as_ref(),
                        change.new.as_ref(),
                        false,
                    )?;
                }
                if total == 0 {
                    writeln!(out, "Working tree clean")?;
                }
                if truncated {
                    let _ = writeln!(
                        io::stderr(),
                        "onedp: showing {} of {} changes (pass --all or --after {:?} for more)",
                        changes.len(),
                        total,
                        last_path.as_deref().unwrap_or("")
                    );
                }
            }
        }
        Command::Log { limit } => {
            let snapshots = pipeline.log(limit)?;
            if json {
                write_json(&mut out, serde_json::json!({ "snapshots": snapshots }))?;
            } else {
                for snapshot in snapshots {
                    writeln!(
                        out,
                        "{}  {}  {}",
                        snapshot.id, snapshot.created_at, snapshot.message
                    )?;
                }
            }
        }
        Command::Show {
            snapshot,
            path,
            max_bytes,
            allow_secret,
        } => {
            let shown = pipeline.show(snapshot, &path, max_bytes, allow_secret)?;
            if json {
                write_json(
                    &mut out,
                    serde_json::json!({
                        "snapshot": snapshot,
                        "path": path,
                        "digest": shown.version.digest,
                        "size": shown.version.size,
                        "executable": shown.version.executable,
                        "content": shown.content,
                    }),
                )?;
            } else {
                write_human_text(&mut out, &shown.content)?;
            }
        }
        Command::Diff {
            from,
            to,
            page,
            text,
            path,
            max_bytes,
            allow_secret,
        } => {
            reject_zero_limit(page.limit)?;
            let resolved_from = from.or(pipeline.head()?);
            if text {
                let path = path.expect("clap requires --path with --text");
                let outcome =
                    pipeline.diff_text(resolved_from, to, &path, max_bytes, allow_secret)?;
                if json {
                    write_json(&mut out, &outcome)?;
                } else {
                    write_human_text(&mut out, &outcome.diff)?;
                }
            } else if !json && (page.limit.is_some() || page.all) {
                // Preserve strict streaming bound when --limit is explicitly requested in human mode.
                let mut write_err = None;
                pipeline.diff(resolved_from, to, &page.after, page.limit, |p, a, b| {
                    if write_err.is_none() {
                        if let Err(err) = write_change(&mut out, p, a, b, true) {
                            write_err = Some(err);
                        }
                    }
                })?;
                if let Some(err) = write_err {
                    return Err(err.into());
                }
            } else {
                let cap = page.effective_limit();
                let mut total: u64 = 0;
                let mut changes = Vec::new();
                let mut last_path: Option<String> = None;
                pipeline.diff(resolved_from, to, &page.after, None, |p, a, b| {
                    total += 1;
                    if cap.is_none_or(|n| (changes.len() as u32) < n) {
                        last_path = Some(p.to_owned());
                        changes.push(record_change(p, a, b));
                    }
                })?;
                let truncated = (changes.len() as u64) < total;
                if json {
                    let mut body = serde_json::json!({
                        "from": resolved_from,
                        "to": to,
                        "total": total,
                        "truncated": truncated,
                        "changes": changes,
                    });
                    if truncated {
                        if let Some(next_after) = last_path {
                            body["next_after"] = serde_json::json!(next_after);
                        }
                    }
                    write_json(&mut out, body)?;
                } else {
                    for change in &changes {
                        write_change(
                            &mut out,
                            &change.path,
                            change.old.as_ref(),
                            change.new.as_ref(),
                            true,
                        )?;
                    }
                    if truncated {
                        let _ = writeln!(
                            io::stderr(),
                            "onedp: showing {} of {} changes (pass --all or --after {:?} for more)",
                            changes.len(),
                            total,
                            last_path.as_deref().unwrap_or("")
                        );
                    }
                }
            }
        }
        Command::Restore { snapshot, path, to } => {
            let id = pipeline.require_snapshot(snapshot)?;
            let dest = pipeline.restore(Some(id), path.as_deref(), to.as_deref())?;
            if json {
                write_json(
                    &mut out,
                    serde_json::json!({
                        "snapshot": id,
                        "path": path,
                        "destination": dest,
                    }),
                )?;
            } else {
                writeln!(out, "{}", dest.display())?;
            }
        }
        Command::Lineage { snapshot, page } => {
            reject_zero_limit(page.limit)?;
            pipeline.lineage(snapshot, &page.after, page.limit, out)?
        }
        Command::Run {
            allow_secret,
            declaration,
            timeout,
            command,
        } => {
            if timeout == Some(0) {
                return Err(AppError::usage("--timeout must be at least 1 second").into());
            }
            if timeout.is_some_and(|secs| secs > 7 * 24 * 60 * 60) {
                return Err(AppError::usage("--timeout must be at most 604800 seconds").into());
            }
            let override_command = (!command.is_empty()).then_some(command);
            let outcome =
                pipeline.run(json, allow_secret, declaration, timeout, override_command)?;
            if json {
                let mut body = serde_json::json!({
                    "before": outcome.before,
                    "after": outcome.after,
                    "exit_code": outcome.exit_code,
                    "ok": outcome.exit_code == 0,
                    "timed_out": outcome.timed_out,
                    "graph_warnings": outcome.graph_warnings,
                });
                if let Some(secs) = outcome.timeout_secs {
                    body["timeout_secs"] = serde_json::json!(secs);
                }
                write_json(&mut out, body)?;
            } else if outcome.exit_code == 0 {
                writeln!(out, "Snapshot {}", outcome.after)?;
            } else if outcome.timed_out {
                let secs = outcome.timeout_secs.unwrap_or(0);
                let _ = writeln!(
                    io::stderr(),
                    "onedp: ETL timed out after {}s (exit code {}); before snapshot {} and failed snapshot {} are available",
                    secs, outcome.exit_code, outcome.before, outcome.after
                );
            } else {
                let _ = writeln!(
                    io::stderr(),
                    "onedp: ETL failed with exit code {}; before snapshot {} and failed snapshot {} are available",
                    outcome.exit_code, outcome.before, outcome.after
                );
            }
            if outcome.exit_code == 0 {
                return Ok(ExitCode::SUCCESS);
            }
            let code = u8::try_from(outcome.exit_code & 0xff).unwrap_or(1);
            return Ok(ExitCode::from(if code == 0 { 1 } else { code }));
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn write_human_text(out: &mut impl Write, text: &str) -> io::Result<()> {
    if !io::stdout().is_terminal() {
        return out.write_all(text.as_bytes());
    }
    for ch in text.chars() {
        if ch == '\n' || ch == '\t' || !ch.is_control() {
            write!(out, "{ch}")?;
        } else {
            write!(out, "\\u{{{:x}}}", ch as u32)?;
        }
    }
    Ok(())
}

#[derive(Serialize)]
struct SkillInstall {
    status: &'static str,
    path: PathBuf,
    version: &'static str,
    digest: String,
}

fn install_skill(dir: Option<PathBuf>, force: bool) -> Result<SkillInstall> {
    let dest_dir = match dir {
        Some(dir) => dir,
        None => {
            let home = env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .ok_or("HOME is not set; pass --dir")?;
            PathBuf::from(home)
                .join(".agents")
                .join("skills")
                .join("onedp")
        }
    };
    let target = dest_dir.join("SKILL.md");
    let digest = hex::encode(Sha256::digest(BUNDLED_SKILL.as_bytes()));
    let version = env!("CARGO_PKG_VERSION");
    let status = match fs::symlink_metadata(&target) {
        Ok(meta) => {
            if !meta.is_file() {
                return Err(AppError::refused(
                    ErrorReason::DestinationExists,
                    format!(
                        "refusing to overwrite non-regular file at {}",
                        target.display()
                    ),
                    Some("Choose another --dir, or replace the non-regular path yourself.".into()),
                )
                .into());
            }
            let existing = fs::read(&target)?;
            if existing == BUNDLED_SKILL.as_bytes() {
                "unchanged"
            } else if !force {
                return Err(AppError::refused(
                    ErrorReason::DestinationExists,
                    format!(
                        "existing skill differs at {}; review it or pass --force to overwrite",
                        target.display()
                    ),
                    Some("Review the existing skill before replacing it.".into()),
                )
                .into());
            } else {
                let mut tmp = tempfile::NamedTempFile::new_in(&dest_dir)?;
                tmp.write_all(BUNDLED_SKILL.as_bytes())?;
                tmp.as_file().sync_all()?;
                tmp.persist(&target).map_err(|e| e.error)?;
                "updated"
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            fs::create_dir_all(&dest_dir)?;
            let mut tmp = tempfile::NamedTempFile::new_in(&dest_dir)?;
            tmp.write_all(BUNDLED_SKILL.as_bytes())?;
            tmp.as_file().sync_all()?;
            tmp.persist_noclobber(&target).map_err(|e| e.error)?;
            "installed"
        }
        Err(err) => return Err(err.into()),
    };
    Ok(SkillInstall {
        status,
        path: target,
        version,
        digest,
    })
}

fn record_change(path: &str, old: Option<&Version>, new: Option<&Version>) -> Change {
    let kind = match (old, new) {
        (None, Some(_)) => "added",
        (Some(_), None) => "deleted",
        _ => "modified",
    };
    Change {
        kind,
        path: path.to_owned(),
        old: old.cloned(),
        new: new.cloned(),
    }
}

fn write_change(
    out: &mut impl Write,
    path: &str,
    old: Option<&Version>,
    new: Option<&Version>,
    details: bool,
) -> io::Result<()> {
    let kind = match (old, new) {
        (None, Some(_)) => 'A',
        (Some(_), None) => 'D',
        _ => 'M',
    };
    write!(out, "{kind}	{path:?}")?;
    if details {
        for version in [old, new] {
            match version {
                Some(file) => write!(
                    out,
                    "	{} ({} bytes, {})",
                    file.digest,
                    file.size,
                    if file.executable { "+x" } else { "-x" },
                )?,
                None => write!(out, "	-")?,
            }
        }
    }
    writeln!(out)
}

fn is_broken_pipe(error: &(dyn std::error::Error + 'static)) -> bool {
    if let Some(io_err) = error.downcast_ref::<io::Error>() {
        if io_err.kind() == io::ErrorKind::BrokenPipe {
            return true;
        }
    }
    if let Some(json_err) = error.downcast_ref::<serde_json::Error>() {
        if json_err.io_error_kind() == Some(io::ErrorKind::BrokenPipe) {
            return true;
        }
    }
    error.source().is_some_and(is_broken_pipe)
}

fn print_json_error(
    kind: ErrorKind,
    reason: ErrorReason,
    message: &str,
    hint: Option<&str>,
    run: Option<&pipeline::RunFailure>,
) {
    let mut report = serde_json::json!({
        "schema_version": JSON_SCHEMA_VERSION,
        "error": {
            "code": kind.exit_code(),
            "kind": kind.as_str(),
            "reason": reason.as_str(),
            "message": message,
        }
    });
    if let Some(hint) = hint {
        report["error"]["hint"] = serde_json::json!(hint);
    }
    if let Some(run) = run {
        report["error"]["run"] = serde_json::json!(run);
        if matches!(run.phase, "after" | "wait") {
            // Child diagnostics may end without a newline.
            let _ = writeln!(io::stderr());
        }
    }
    let _ = writeln!(io::stderr(), "{report}");
}

fn main() -> ExitCode {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(error) => {
            let json = env::args_os()
                .skip(1)
                .take_while(|arg| arg != "--")
                .any(|arg| arg == "--json");
            if json
                && !matches!(
                    error.kind(),
                    clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion
                )
            {
                print_json_error(
                    ErrorKind::Usage,
                    ErrorReason::InvalidUsage,
                    error.to_string().trim_end(),
                    None,
                    None,
                );
                return ExitCode::from(ErrorKind::Usage.exit_code());
            }
            error.exit();
        }
    };
    let json = cli.json;
    match execute(cli.command, json) {
        Ok(code) => code,
        Err(error) => {
            if is_broken_pipe(error.as_ref()) {
                return ExitCode::SUCCESS;
            }
            let app = error.downcast_ref::<AppError>();
            let kind = app.map_or(ErrorKind::Generic, |e| e.kind);
            let reason = app.map_or(ErrorReason::Error, |e| e.reason);
            let hint = app.and_then(|e| e.hint.as_deref());
            if json {
                print_json_error(
                    kind,
                    reason,
                    &error.to_string(),
                    hint,
                    app.and_then(|e| e.run.as_ref()),
                );
            } else {
                let _ = writeln!(io::stderr(), "onedp: {error}");
            }
            ExitCode::from(kind.exit_code())
        }
    }
}
