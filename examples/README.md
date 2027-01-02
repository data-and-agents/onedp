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
