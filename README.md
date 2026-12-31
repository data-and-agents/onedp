# onedp

Build data pipelines with agents. Version every meaningful change. Give future agents the context to understand, reproduce and improve them.

- **CLI** saves local snapshots, runs a pipeline command, compares file and graph evidence, and restores saved bytes.
- **`$onedp` agent skill** guides discovery, safe execution, validation, recovery, and handoff. [Set up the skill](#set-up-the-agent-skill).
- **Reference pipeline** normalizes real crop biomass labels. [Run the GrassClover example](examples/grassclover/README.md).

## Install from source

Use stable Rust and a C compiler for bundled SQLite. On macOS, install the
Xcode Command Line Tools. On Debian or Ubuntu, install `build-essential`.
From the source checkout, run:

```sh
cargo +stable install --locked --path .
onedp --version
```

Cargo fetches missing locked dependencies. Add `--offline` when the required
crates are already cached. If your shell cannot find `onedp`, add Cargo's
binary directory to `PATH`. It defaults to `$HOME/.cargo/bin`. The installed
CLI runs locally and supports offline workflows.

## Set up the agent skill

From the same checkout, install the packaged Codex skill. If you already have
a skill at the destination, review it before replacing it.

```sh
skill_dir="$HOME/.agents/skills/onedp"
mkdir -p "$skill_dir"
cp skills/onedp/SKILL.md "$skill_dir/SKILL.md"
```

Start a new session after installing the skill. In Codex, you can select it with `$onedp`.
You can also ask in plain language.

> Help me run the onedp GrassClover biomass example. Tell me what it needs before we start. Show what changed, check that every row was kept, and show me how to recover the original data.

After the first download, the example can run offline with verified cached inputs.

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

## Troubleshoot a run

- **Unknown pipeline or unexpected history.** Check your working directory and the nearest `.onedp`. Use a dedicated directory for each pipeline.
- **Invalid command or failed process.** Inspect `onedp.json`, `onedp log`, and `onedp status`. Invalid config can prevent capture. A process failure leaves the saved before snapshot and can leave changed working files. Recover into a fresh path before retrying a mutating stage. If the process exits successfully but the after capture fails, inspect the live outputs and capture error before running it again.
- **Graph warning after a save.** Keep the saved ID, fix the indexing error, and run `onedp graph index SNAPSHOT`. Discovery can also inspect a saved snapshot without an index. Pinned graph queries such as `context` and `changes` require an index.
- **Unexpected output or missing rows.** Pin the before and after IDs. Restore both versions to fresh paths and compare keys, row counts, and values. Use the file diff and graph to locate evidence. Use the transform logic and explicit checks to explain data-level changes.

## Local storage and limits

Keep secrets, logs, virtual environments, and unrelated data outside the
pipeline directory. Capture includes regular files matched by Git ignore
rules. It skips symlinks, Git metadata, onedp state, and nested pipelines.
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
