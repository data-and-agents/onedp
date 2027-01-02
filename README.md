# onedp

**[Visit onedp.dev](https://onedp.dev)**

Build data pipelines with agents. Version every meaningful change. Give future agents the context to understand, reproduce and improve them.

- **CLI** saves local snapshots, runs a pipeline command, compares file and graph evidence, and restores saved bytes.
- **`$onedp` agent skill** guides discovery, safe execution, validation, recovery, and handoff. [Set up the skill](#set-up-the-agent-skill).
- **Reference pipeline** normalizes real crop biomass labels. [Run the GrassClover example](examples/grassclover/README.md).
- **Synthetic examples** [Trace and restore finance and vision datasets](examples/README.md).

## Install the CLI

Install stable Rust and Cargo via [rustup](https://rustup.rs/) and a C compiler for SQLite.

```sh
cargo install onedp --locked
onedp --version
```

[Installation alternatives](#installation-alternatives) · [Set up the agent skill](#set-up-the-agent-skill)

## Installation alternatives

<a name="prebuilt-binaries-and-checksums"></a>
<details>
<summary>Prebuilt binaries and checksums</summary>

Download the archive for Apple Silicon macOS or x86-64 Linux and its
`SHA256SUMS` from the same [GitHub release](https://github.com/data-and-agents/onedp/releases).
Before extracting an archive, run `shasum -a 256 ARCHIVE` on macOS or
`sha256sum ARCHIVE` on Linux, replacing `ARCHIVE` with its filename. Check that
the digest matches the entry for that filename in `SHA256SUMS`. Extract the
verified archive and place `onedp` in a directory on your `PATH`.

The macOS binary is ad hoc signed. If Gatekeeper blocks it,
[install from source](#install-from-source).

</details>

<a name="install-from-source"></a>
<details>
<summary>Install from source</summary>

`cargo install onedp --locked` uses the published crates.io package and its
lockfile. To try checkout features such as `onedp preview` if they are
unavailable in your installed version, build from the repository root.
Install the Xcode Command Line Tools on macOS or `build-essential` on Debian
or Ubuntu if you need a C compiler.

```sh
cargo +stable install --locked --path .
onedp --version
```

Cargo's bin directory defaults to `$HOME/.cargo/bin`. Add it to `PATH` if your
shell cannot find `onedp` after either Cargo install. Add `--offline` to the
install command when the required crates are already cached.

</details>

## Set up the agent skill

<details>
<summary>Install and use the skill</summary>

Download the `onedp-skill` archive from the
[GitHub release](https://github.com/data-and-agents/onedp/releases) for your
CLI version. [Verify its checksum](#prebuilt-binaries-and-checksums) before
extracting it. Review any existing skill at the destination before replacing it.

```sh
skill_dir="$HOME/.agents/skills/onedp"
mkdir -p "$skill_dir"
cp onedp/SKILL.md "$skill_dir/SKILL.md"
```

From a source checkout, use [`skills/onedp/SKILL.md`](skills/onedp/SKILL.md)
as the source file.

Start a new session after installing the skill. In Codex, select it with
`$onedp` or ask in plain language.

> Help me use onedp to track changes and recover files in my project.

</details>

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
