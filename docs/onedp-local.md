# Local pipeline usage and architecture

Run `onedp init` in each pipeline directory. Edit and track `onedp.json`
alongside the pipeline's code, locks, and data. Run `onedp snapshot -m "Initial inputs"`
to save that tree. Run `onedp status` or `onedp diff` to see pending file changes,
`onedp log` to find an earlier snapshot, and `onedp lineage` to see recorded
inputs and execution evidence. Run `onedp restore 1 --to ../recovered` to recover
the first snapshot into a new directory.

To recover the ledger partition used for a month-end reconciliation, run this
from the pipeline containing snapshot 12.

```sh
onedp restore 12 --path ledger/2026-11/transactions.parquet --to ../november-transactions.parquet
```

Supply the exact pipeline-relative path and a new output filename outside any
initialized repository. The parent directory must already exist. The command
reads the selected file from history, verifies its length and SHA-256 digest,
and publishes it with the recorded owner executable bit.

`onedp run` explicitly runs the argument vector from `onedp.json` in the
pipeline root. It captures the tree before and after a successful process.
It records those snapshots, the command, and success as lineage. The program
uses the working directory and the invoking user's permissions. The record
describes the trees observed before and after execution. Exact file reads,
writes, dependencies outside the tree, and reproducibility are outside this
evidence.

## Storage and limits

Each pipeline owns its own `.onedp/history.sqlite3` and starts its snapshot
numbering at 1. The nearest ancestor containing `.onedp` owns a command.
A nested pipeline owns its whole subtree. Snapshots include regular files,
including configs and dependency locks, and skip symlinks, `.git`, internal
state, and nested pipelines. Snapshots do not otherwise interpret Git ignore
rules. Use a dedicated directory for files you want to version.

A snapshot has a parent ID and ordered file entries with content digests and
executable bits. A run snapshot also references its before snapshot and command.
An embedded SQLite transaction publishes file entries and deduplicated bytes
together. A content store with a separate index would need recovery across both
stores. SQLite also gives concurrent writers a per-pipeline lock. There is no
shared catalog or service.

Snapshot and restore stream file contents. Paths use UTF-8 and allow up to 64 directory levels. The first format allows up to 256 MiB
per file, 1 GiB per tree, and a 4 GiB catalog per pipeline.
A rejected snapshot leaves history intact. The rollback journal and per-file
staging can use extra space during capture. History keeps old snapshots when the
catalog fills. Restore verifies file contents and publishes into a fresh path.
File modes restore as owner-only readable and writable, with executable bits
restored for the owner. Empty directories and timestamps are outside the format.

Commands resolve a pipeline at startup. Keep the working tree stable during
snapshot and restore and stop writers before copying the pipeline for backup.
Capture records bytes observed during traversal. It cannot freeze arbitrary
editor or ETL writes.

Diff and lineage accept `--limit N` and `--after PATH`. Pass the last returned logical path to continue in UTF-8 byte order. Pin snapshot IDs for repeatable pages. Working-tree comparisons scan and hash the live tree into a temporary SQLite database on each invocation. Snapshot diffs seek both manifests and scan until they find enough changes. Graph indexing and queries still materialize complete projections.
