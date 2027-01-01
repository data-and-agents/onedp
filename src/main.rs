use clap::{Parser, Subcommand};
use pipeline::{Pipeline, Version};
use std::{env, path::PathBuf, process::ExitCode};

mod graph;
mod manifest;
mod pack;
mod pipeline;
mod tree;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Parser)]
#[command(version, about = "Save, compare, and restore local pipeline snapshots")]
struct Cli {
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
        /// Allow snapshotting files that match the built-in secret deny list.
        #[arg(long)]
        allow_secret: bool,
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

fn execute(command: Command) -> Result<ExitCode> {
    let cwd = env::current_dir()?.canonicalize()?;
    if let Command::Init { graph, no_graph } = command {
        let maintenance = if graph || no_graph { Some(graph) } else { None };
        Pipeline::init(&cwd, maintenance)?;
        println!("Initialized {}", cwd.display());
        return Ok(ExitCode::SUCCESS);
    }

    if let Command::Graph(command) = command {
        let pipeline = Pipeline::discover_read_only(&cwd)?;
        graph::execute(&pipeline, command)?;
        return Ok(ExitCode::SUCCESS);
    }
    let mut pipeline = Pipeline::discover(&cwd)?;
    match command {
        Command::Init { .. } | Command::Graph(_) => unreachable!(),
        Command::Snapshot {
            message,
            allow_secret,
        } => println!("{}", pipeline.snapshot(&message, allow_secret)?),
        Command::Status => {
            let head = pipeline.head()?;
            match head {
                Some(id) => println!("Snapshot {id}"),
                None => println!("No snapshots"),
            }
            if pipeline.diff(head, None, "", None, |p, a, b| print_change(p, a, b, false))? == 0 {
                println!("Working tree clean");
            }
        }
        Command::Log { limit } => {
            for snapshot in pipeline.log(limit)? {
                println!(
                    "{}  {}  {}",
                    snapshot.id, snapshot.created_at, snapshot.message
                );
            }
        }
        Command::Diff { from, to, page } => {
            pipeline.diff(
                from.or(pipeline.head()?),
                to,
                &page.after,
                page.limit,
                |p, a, b| print_change(p, a, b, true),
            )?;
        }
        Command::Restore { snapshot, path, to } => {
            println!(
                "{}",
                pipeline
                    .restore(snapshot, path.as_deref(), to.as_deref())?
                    .display()
            );
        }
        Command::Lineage { snapshot, page } => {
            pipeline.lineage(snapshot, &page.after, page.limit, std::io::stdout().lock())?
        }
        Command::Run { allow_secret } => {
            let outcome = pipeline.run(allow_secret)?;
            if outcome.exit_code == 0 {
                println!("Snapshot {}", outcome.after);
                return Ok(ExitCode::SUCCESS);
            }
            eprintln!(
                "onedp: ETL failed with exit code {}; before snapshot {} and failed snapshot {} are available",
                outcome.exit_code, outcome.before, outcome.after
            );
            let code = u8::try_from(outcome.exit_code & 0xff).unwrap_or(1);
            return Ok(ExitCode::from(if code == 0 { 1 } else { code }));
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn print_change(path: &str, old: Option<&Version>, new: Option<&Version>, details: bool) {
    let kind = match (old, new) {
        (None, Some(_)) => 'A',
        (Some(_), None) => 'D',
        _ => 'M',
    };
    print!("{kind}\t{path:?}");
    if details {
        for version in [old, new] {
            match version {
                Some(file) => print!(
                    "\t{} ({} bytes, {})",
                    file.digest,
                    file.size,
                    if file.executable { "+x" } else { "-x" },
                ),
                None => print!("\t-"),
            }
        }
    }
    println!();
}

fn main() -> ExitCode {
    match execute(Cli::parse().command) {
        Ok(code) => code,
        Err(error) => {
            eprintln!("onedp: {error}");
            ExitCode::FAILURE
        }
    }
}
