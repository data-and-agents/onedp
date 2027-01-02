use clap::{Parser, Subcommand};
use pipeline::{Pipeline, Version};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    env, fmt, fs,
    io::{self, Write},
    path::PathBuf,
    process::ExitCode,
};

mod graph;
mod manifest;
mod pack;
mod pipeline;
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

#[derive(Debug)]
pub(crate) struct AppError {
    pub kind: ErrorKind,
    pub message: String,
    pub run: Option<pipeline::RunFailure>,
}

#[allow(dead_code)]
impl AppError {
    pub(crate) fn usage(message: impl Into<String>) -> Self {
        Self {
            kind: ErrorKind::Usage,
            message: message.into(),
            run: None,
        }
    }

    pub(crate) fn refused(message: impl Into<String>) -> Self {
        Self {
            kind: ErrorKind::Refused,
            message: message.into(),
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
    Status,
    /// List recent snapshots, newest first.
    Log {
        #[arg(short = 'n', long, default_value_t = 20)]
        limit: u32,
    },
    /// Compare two snapshots, or compare the latest snapshot with current files.
    Diff {
        from: Option<i64>,
        to: Option<i64>,
        #[command(flatten)]
        page: Page,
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
    /// Run the command in onedp.json with your permissions.
    Run {
        #[command(flatten)]
        declaration: pipeline::Declaration,
        /// Allow snapshotting files that match the built-in secret deny list.
        #[arg(long)]
        allow_secret: bool,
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

    if let Command::Preview { allow_secret } = command {
        let preview = Pipeline::preview(&cwd, allow_secret)?;
        if json {
            write_json(&mut out, &preview)?;
        } else {
            for entry in &preview.entries {
                let action = match entry.action {
                    tree::Action::Include => "include",
                    tree::Action::Exclude => "exclude",
                    tree::Action::Prune => "prune",
                    tree::Action::Refuse => "refuse",
                };
                write!(out, "{action}\t{:?}\t{}", entry.path, entry.reason)?;
                if let Some(size) = entry.size {
                    write!(out, "\t{size} bytes")?;
                }
                if entry.likely_secret {
                    write!(out, "\tlikely secret")?;
                }
                writeln!(out)?;
            }
            writeln!(
                out,
                "{} files, {} bytes, {} refused",
                preview.files, preview.bytes, preview.refused
            )?;
        }
        if preview.refused != 0 {
            return Err(AppError::refused("capture would refuse likely secrets; review the preview and remove them from capture").into());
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
        Command::Status => {
            let head = pipeline.head()?;
            if json {
                let mut changes = Vec::new();
                pipeline.diff(head, None, "", None, |p, a, b| {
                    changes.push(record_change(p, a, b));
                })?;
                write_json(
                    &mut out,
                    serde_json::json!({
                        "head": head,
                        "clean": changes.is_empty(),
                        "changes": changes,
                    }),
                )?;
            } else {
                match head {
                    Some(id) => writeln!(out, "Snapshot {id}")?,
                    None => writeln!(out, "No snapshots")?,
                }
                let mut write_err = None;
                let count = pipeline.diff(head, None, "", None, |p, a, b| {
                    if write_err.is_none() {
                        if let Err(err) = write_change(&mut out, p, a, b, false) {
                            write_err = Some(err);
                        }
                    }
                })?;
                if let Some(err) = write_err {
                    return Err(err.into());
                }
                if count == 0 {
                    writeln!(out, "Working tree clean")?;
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
        Command::Diff { from, to, page } => {
            let resolved_from = from.or(pipeline.head()?);
            if json {
                let mut changes = Vec::new();
                pipeline.diff(resolved_from, to, &page.after, page.limit, |p, a, b| {
                    changes.push(record_change(p, a, b));
                })?;
                write_json(
                    &mut out,
                    serde_json::json!({
                        "from": resolved_from,
                        "to": to,
                        "changes": changes,
                    }),
                )?;
            } else {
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
            pipeline.lineage(snapshot, &page.after, page.limit, out)?
        }
        Command::Run {
            allow_secret,
            declaration,
        } => {
            let outcome = pipeline.run(json, allow_secret, declaration)?;
            if json {
                write_json(
                    &mut out,
                    serde_json::json!({
                        "before": outcome.before,
                        "after": outcome.after,
                        "exit_code": outcome.exit_code,
                        "ok": outcome.exit_code == 0,
                        "graph_warnings": outcome.graph_warnings,
                    }),
                )?;
            } else if outcome.exit_code == 0 {
                writeln!(out, "Snapshot {}", outcome.after)?;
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
                return Err(AppError::refused(format!(
                    "refusing to overwrite non-regular file at {}",
                    target.display()
                ))
                .into());
            }
            let existing = fs::read(&target)?;
            if existing == BUNDLED_SKILL.as_bytes() {
                "unchanged"
            } else if !force {
                return Err(AppError::refused(format!(
                    "existing skill differs at {}; review it or pass --force to overwrite",
                    target.display()
                ))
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

fn print_json_error(kind: ErrorKind, message: &str, run: Option<&pipeline::RunFailure>) {
    let mut report = serde_json::json!({
        "schema_version": JSON_SCHEMA_VERSION,
        "error": {
            "code": kind.exit_code(),
            "kind": kind.as_str(),
            "message": message,
        }
    });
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
                print_json_error(ErrorKind::Usage, error.to_string().trim_end(), None);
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
            if json {
                print_json_error(kind, &error.to_string(), app.and_then(|e| e.run.as_ref()));
            } else {
                let _ = writeln!(io::stderr(), "onedp: {error}");
            }
            ExitCode::from(kind.exit_code())
        }
    }
}
