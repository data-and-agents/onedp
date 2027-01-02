# Trace a saved metric and recover a dataset

From the repository root, use a POSIX shell with Python 3, mktemp, cmp and
onedp 0.3.0 on PATH. The examples use only the Python standard library.
Install the CLI with Cargo if needed.

```sh
cargo install onedp --version '=0.3.0' --locked
sh examples/replay.sh finance
sh examples/replay.sh vision
```

- [Finance](finance/build_features.py) writes synthetic loans to CSV.
  Dropping loans with missing scores changes the default rate.
- [Vision](vision/curate.py) writes synthetic annotations to JSON.
  A stricter confidence filter removes the only child pedestrian.
  Image names are placeholders.

[The replay script](replay.sh) prints a fresh temporary directory for each
example. Inside its pipeline directory, each run saves a before and after
snapshot. The script profiles the dataset at snapshots 2 and 4 and traces
a value the Python script wrote to `metrics.json`. Agent and intent are
caller declarations.

The third run deliberately exits 1 after a partial write. Look for the
failed exit and unchanged metric file in the trace from 4 to 6. The old
value survived the failure. The script restores snapshot 2 into a separate
`recovered` directory, checks the dataset against the baseline byte for
byte and leaves the damaged file in `pipeline` for inspection.

For a real dataset, see [GrassClover](grassclover/README.md).

## Query a train and validation graph

From the repository root with Python 3.8+ and Cargo, run

```sh
cargo build --locked
PATH="$PWD/target/debug:$PATH" python3 examples/vision_graph/replay.py
cargo test --locked --test reliability -- --nocapture
```

The [replay](vision_graph/replay.py) prints a temporary directory. Inspect
`evidence.json` there and repeat these queries inside its `pipeline`
directory with onedp on PATH.

```sh
onedp graph neighbors 2 train:category:2
onedp graph neighbors 4 train:category:2
onedp graph explain 4 validation:image:1
onedp graph changes 3 4 --dataset train
onedp graph trace 2 4 --code curate.py --dataset train.json --metric metrics.json --pointer /labels
onedp graph profile 4 counts.json --from 2
```

The [curator](vision_graph/curate.py) generates two COCO datasets with
overlapping local IDs. Each version in the report scopes entity IDs by
snapshot and dataset. Annotation rows link images to categories by ID.
The source pointer selects the saved annotation. Image evidence includes
the source path and digest. Each dataset trace links the selected script,
run snapshots and dataset to the same aggregate label count.

- **Observed by onedp.** The bike category loses its only annotation.
  The saved count falls from 3 to 2 and the mean per split from 1.5 to 1.
  Train image 2 changes pixels. Compare parent 3 to child 4 for transform
  declarations and after snapshots 2 and 4 for run metrics.
- **Declared.** Dataset IDs stand for splits by convention. The config
  declares a color update. Pixels are consistent with it and cause remains
  unknown. Intent and selected trace paths do not prove reads or writes.
- **Derived by Python.** The set of used labels loses bike. Train image 2
  and validation image 1 change bytes. Validation image 1 now duplicates
  train image 1 by SHA-256. This check misses re-encoded or near duplicates.

Directories `2` and `4` are complete restores. The replay checks each
against its captured tree and verifies the live pipeline stays changed.
The fixture assumes fixed image IDs and complete, trusted local mappings.

The integration test also restores baseline, changed and malformed bytes
for chat JSONL, hourly CSV, one-pixel PPM, GeoJSON and sales CSV. Python
checks unanswered prompts, intervals, pixel length and coordinate range.
These checks cover the synthetic examples only. Native profiles measure
sales means and reject the ragged CSV. A readable series CSV can still
contain an invalid timestamp.
