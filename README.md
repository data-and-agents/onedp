# onedp

`onedp` saves local pipeline files as numbered snapshots. Compare snapshots,
restore a file or a full tree, and query dataset and lineage evidence from saved
files. Each pipeline keeps its history in a local SQLite catalog and immutable content packs.

## Install from source

Install the stable Rust toolchain with `rustup`. The build also needs a C
compiler for SQLite. On macOS, use the Xcode Command Line Tools. On Debian
or Ubuntu, use `build-essential`. Cargo downloads missing dependencies during
installation. The installed CLI runs offline. Run these commands from the
source directory.

```sh
cargo +stable install --locked --path .
onedp --version
```

If your shell cannot find `onedp`, add Cargo's binary directory to your
`PATH`. The default is `$HOME/.cargo/bin`.

## Save, compare, and restore snapshots

From this source directory, copy the synthetic examples to a new pipeline.
The three input files contain generated data and require no download.

```sh
demo="$(mktemp -d)"
mkdir "$demo/pipeline"
cp examples/inventory.csv examples/instances.json examples/sample.ppm "$demo/pipeline/"
cd "$demo/pipeline"
onedp init --graph
first="$(onedp snapshot -m 'Initial inventory')"
printf 'item,count\napples,3\n' > inventory.csv
second="$(onedp snapshot -m 'Add one apple')"
```

`first` and `second` hold snapshot IDs 1 and 2. Compare the saved versions and
recover both the full first snapshot and its inventory file.

```sh
onedp diff "$first" "$second"
onedp restore "$first" --to ../inventory-original
onedp restore "$first" --path inventory.csv --to ../inventory-original.csv
cat ../inventory-original.csv
```

The diff lists `inventory.csv` as modified. The restored CSV contains
`apples,2` and the pipeline CSV contains `apples,3`. Restore requires a new
destination outside any initialized pipeline.

```sh
onedp graph discover "$second"
onedp graph context "$second"
```

Discovery reports an inferred COCO image root and a CSV schema sample. Context
reports the saved image, category, and annotation for the second snapshot.
See the [COCO graph guide and optional Codex skill](docs/onedp-graph.md) and the
[dbt and OpenLineage guide](docs/onedp-interoperability.md).

## Local limits

- Run commands from the pipeline directory or a subdirectory. The nearest
  initialized parent supplies the history. If a directory belongs to a
  repository with an incompatible storage format, start a pipeline elsewhere.
- Snapshots save regular files, including files matched by Git ignore rules.
  They skip symlinks, Git metadata, onedp state, and nested pipelines. Keep
  secrets outside the pipeline directory.
- Save a stable tree. Capture cannot freeze changes from editors or other
  processes. Stop writers before backing up the pipeline, including its entire
  `.onedp` directory.
- A file can be up to 256 MiB, a tree up to 1 GiB, and a history database up to
  4 GiB. Restore preserves file bytes and the owner executable bit. See the
  [local storage and lineage guide](docs/onedp-local.md).
- Only run `onedp run` with a trusted `onedp.json`. The command executes with
  your permissions. Recorded lineage describes the before and after trees and
  the command. It does not trace individual reads or writes.
- Graph results describe evidence in saved files and can be partial. Check
  coverage and truncation before interpreting changes. An OpenLineage report
  from a file does not establish that onedp executed the job.

onedp uses the [Apache License, Version 2.0](LICENSE). See the [project notice](NOTICE).

See [contribution requirements](CONTRIBUTING.md), [security reporting](SECURITY.md),
and [source provenance and licensing](PROVENANCE.md).
