# onedp

**[Visit onedp.dev](https://onedp.dev)**

Build data pipelines with agents. Version every meaningful change. Give future agents the context to understand, reproduce and improve them.

- **CLI** saves local snapshots, runs a pipeline command, compares file and graph evidence, and restores saved bytes.
- **`$onedp` agent skill** guides discovery, safe execution, validation, recovery, and handoff. [Set up the skill](#set-up-the-agent-skill).
- **Reference pipeline** normalizes real crop biomass labels. [Run the GrassClover example](examples/grassclover/README.md).
- **Synthetic examples** [Trace and restore finance and vision datasets](examples/README.md).

## Install the CLI

Run the following in a terminal after the
[v0.4.0 GitHub release](https://github.com/data-and-agents/onedp/releases/tag/v0.4.0)
is available. It downloads the archive and `SHA256SUMS` over HTTPS and
checks the entry for your archive before extraction or installation.

```sh
(
  set -eu
  case "$(uname -s)/$(uname -m)" in
    Darwin/arm64)
      target=aarch64-apple-darwin
      ;;
    Linux/x86_64)
      target=x86_64-unknown-linux-musl
      ;;
    *)
      printf '%s\n' 'No v0.4.0 binary archive for this system. See Install from source.' >&2
      exit 1
      ;;
  esac

  release=https://github.com/data-and-agents/onedp/releases/download/v0.4.0
  archive="onedp-v0.4.0-${target}.tar.gz"
  download_dir=$(mktemp -d "${TMPDIR:-/tmp}/onedp.XXXXXX")
  trap 'rm -rf -- "$download_dir"' 0
  cd "$download_dir"
  curl --disable --fail --silent --show-error --location --proto '=https' --proto-redir '=https' \
    --output "$archive" "$release/$archive"
  curl --disable --fail --silent --show-error --location --proto '=https' --proto-redir '=https' \
    --output SHA256SUMS "$release/SHA256SUMS"

  awk -v archive="$archive" '
    NF == 2 && $2 == archive && length($1) == 64 && $1 ~ /^[0-9a-fA-F]+$/ {
      print $1 "  " archive
      matches++
    }
    END { if (matches != 1) exit 1 }
  ' SHA256SUMS > archive.sha256 || {
    printf 'Expected one checksum for %s in SHA256SUMS.\n' "$archive" >&2
    exit 1
  }
  case "$target" in
    aarch64-apple-darwin) shasum -a 256 -c archive.sha256 ;;
    x86_64-unknown-linux-musl) sha256sum -c archive.sha256 ;;
  esac

  tar -xzf "$archive"
  mkdir -p "$HOME/.local/bin"
  install -m 755 onedp "$HOME/.local/bin/onedp"
  "$HOME/.local/bin/onedp" --version
)
```

Add `$HOME/.local/bin` to `PATH` in the shells where you use onedp.

The Apple Silicon binary has an ad hoc signature and no Apple notarization.
Gatekeeper can block a browser-downloaded copy that carries quarantine
metadata. Use the terminal download above. If macOS still blocks execution,
[build from source](#install-from-source).

If v0.4.0 is available on crates.io, you can also use
`cargo install onedp --version '=0.4.0' --locked` with the build prerequisites
below.

### Install from source

Use stable Rust (minimum 1.89) and a C compiler for bundled SQLite. On macOS, install the
Xcode Command Line Tools. On Debian or Ubuntu, install `build-essential`.
Run this command from the source checkout.

```sh
cargo +stable install --locked --path .
onedp --version
```

Cargo fetches missing locked dependencies. Add `--offline` when the required
crates are already cached. If your shell cannot find `onedp`, add Cargo's
binary directory to `PATH`. It defaults to `$HOME/.cargo/bin`. The installed
CLI runs locally and supports offline workflows.

## Set up the agent skill

Download `onedp-skill-v0.4.0.tar.gz` from the same GitHub release. Compare the
digest against `SHA256SUMS` before extracting it. Review any existing skill
at the destination before replacing it.

```sh
tar -xzf onedp-skill-v0.4.0.tar.gz
skill_dir="$HOME/.agents/skills/onedp"
mkdir -p "$skill_dir"
cp onedp/SKILL.md "$skill_dir/SKILL.md"
```

From a source checkout, use `skills/onedp/SKILL.md` as the source file.

Start a new session after installing the skill. In Codex, you can select it with `$onedp`.
You can also ask in plain language.

> Help me run the onedp GrassClover biomass example. Tell me what it needs before we start. Show what changed, check that every row was kept, and show me how to recover the original data.

After the first download, the example can run offline with verified cached inputs.

## Preview a capture

In an initialized pipeline, run `onedp preview` before saving or running a
command. Use `onedp preview --json` for automation. It lists file sizes,
selection reasons, pruned directories and likely-secret refusals without
saving data, updating indexes or executing the command. Check for missing
inputs and unwanted files. Keep the tree quiet. Each save checks it again.

**Upgrading from 0.3.0** — `onedp.json` includes and `.onedpignore` negations
can bring back Git-ignored files. They no longer authorize likely secrets.
Move those files outside capture. Only an explicit `--allow-secret` on
`snapshot` or `run` authorizes them for that invocation. See
[capture rules and limits](docs/onedp-local.md#preview-and-capture-rules).

## Read the evidence and recover data

Run the CLI from the pipeline directory or a subdirectory. The nearest
initialized pipeline owns the command. `onedp init --graph` enables
automatic indexing. In a dedicated pipeline, set `onedp.json` to a JSON object
with a `command` array, such as `{"command":["python3","transform.py"]}`.
`onedp run` reads that argument vector from the saved before tree and runs it
in the pipeline root with your permissions. It prints `Snapshot N` after a
successful run and capture. `onedp snapshot -m "message"` instead saves the
working tree directly and prints the numeric ID.

In a fresh example pipeline, the first successful run saves snapshots 1 and 2.
Use the IDs from your own history in any other pipeline.

```sh
onedp log
onedp lineage 2
onedp diff 1 2
onedp graph discover 2
onedp restore 1 --path biomass.csv --to ../biomass-before.csv
```

- `lineage` reports saved path digests, the parent ID, and recorded run evidence when available. `diff` reports added, deleted, or modified files, with digests and sizes. Use `status` for live changes since the latest snapshot.
- `restore` requires a fresh path outside any initialized pipeline. The parent directory must exist. Omit `--path` and supply a fresh directory to recover the full tree. Restore verifies bytes and preserves the owner executable bit.
- Discovery samples CSV and JSON schemas and reads Parquet schema metadata. Indexed queries report dataset coverage, relationships, and source evidence. Check coverage and truncation before drawing conclusions. See [dataset evidence](docs/onedp-graph.md) and [integrations](docs/onedp-interoperability.md).

[Trace a metric shift](docs/onedp-graph.md#trace-a-metric-shift) in two local
runs. The example adds one row, raises the mean from 3 to 4 and changes a
saved total from 6 to 12. Use `graph profile` to compare saved CSV or JSON
data and `graph trace` to inspect the metric alongside code and run outcomes.
Optional `onedp run --agent` and `--intent` values record what the caller
declared. Check coverage and exit codes before drawing conclusions.

## Troubleshoot a run

- **Unknown pipeline or unexpected history.** Check your working directory and the nearest `.onedp`. Use a dedicated directory for each pipeline.
- **Invalid command or failed process.** Inspect `onedp.json`, `onedp log`, and `onedp status`. Invalid config can prevent capture. A process failure leaves the saved before snapshot and can leave changed working files. Recover into a fresh path before retrying a mutating stage. If the process exits successfully but the after capture fails, inspect the live outputs and capture error before running it again.
- **Graph warning after a save.** Keep the saved ID, fix the indexing error, and run `onedp graph index SNAPSHOT`. Discovery can also inspect a saved snapshot without an index. Pinned graph queries such as `context` and `changes` require an index.
- **Unexpected output or missing rows.** Pin the before and after IDs. Restore both versions to fresh paths and compare keys, row counts, and values. Use the file diff and graph to locate evidence. Use the transform logic and explicit checks to explain data-level changes.

## Local storage and limits

Keep secrets, logs, virtual environments, and unrelated data outside the
pipeline directory. Capture respects configured filters, `.onedpignore`,
`.gitignore` and repository excludes, in that order. It skips symlinks,
Git metadata, onedp state and nested pipelines.
Use trusted code and keep credentials out of command arguments and saved files.

New pipelines keep a local SQLite catalog and immutable content packs.
Identical file bytes share one stored payload within the pipeline. Changed
files use whole new payloads, so repeated rewrites of large files can grow
history even with one working copy. Graph indexes add storage. Stop writers
and back up the whole `.onedp` directory. Capture scans the tree and cannot
freeze changes. Limits include 256 MiB per file, 1 GiB per tree, and 4 GiB
per catalog, plus a maximum of 64 directory levels. See [local storage and execution](docs/onedp-local.md).

Run lineage records the command, exit success, and observed before and after
trees. It leaves per-file access, external inputs, and causality unresolved.
A graph result reflects the available saved evidence. If a source was missing
or only partly read, check the saved files before drawing conclusions.

onedp uses [Apache-2.0](LICENSE). See the [project notice](NOTICE),
[contribution requirements](CONTRIBUTING.md), [security reporting](SECURITY.md),
and [source provenance](PROVENANCE.md).

## Machine-readable output and exit codes

Pass `--json` before or after a subcommand (`init`, `preview`, `snapshot`, `status`, `log`,
`diff`, `restore`, `run`) to emit a single JSON object with `"schema_version": 1`
on stdout. In `--json` mode, `onedp run` redirects the pipeline command's stdout
to stderr so stdout remains valid JSON, and errors are written as JSON to stderr.
Require a complete result. A child can exit with the same code as a tool
error, and a closed stdout pipe exits quietly with code `0`. Check saved IDs,
`graph_warnings` and [run failure details](docs/onedp-local.md#automation-and-recovery)
before deciding what to do next.

| Exit code | Meaning |
| --- | --- |
| `0` | Success (or broken pipe on stdout) |
| `1` | Runtime or catalog error |
| `2` | Invalid arguments or usage error |
| `3` | Refused by policy (for example, secret gate) |
| child code | `onedp run` exits with the pipeline command's exit code (`128 + signal` on Unix signal termination) |
