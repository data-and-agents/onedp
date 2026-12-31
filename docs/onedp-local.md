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
New pipelines use catalog format 3. Each distinct file digest identifies one
range in a raw pack under `.onedp/packs`. The pack filename is the SHA-256
digest of its concatenated bytes. A capture writes at most one new pack.
SQLite records relative pack names, offsets, and lengths. Back up or move the
entire `.onedp` directory with writers stopped.

An immediate SQLite transaction serializes captures. The writer syncs a small
publication record and the pack directory before linking the finished pack under
its final name. It syncs the directory again before committing the snapshot.
After an interruption the next capture removes pending bytes and uses the
publication record to remove a final pack only if the catalog has no reference
to it. Format 1 histories continue to read and write their original SQLite
BLOBs. Format 2 histories keep their pack files and row-per-path manifests.
Reinitializing an existing history preserves its format.

Snapshot and restore stream file contents. Paths use UTF-8 and allow up to 64 directory levels. All three formats allow up to 256 MiB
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

Diff and lineage accept `--limit N` and `--after PATH`. Pass the last returned logical path to continue in UTF-8 byte order. Pin snapshot IDs for repeatable pages. Working-tree comparisons scan and hash the live tree into a temporary SQLite database on each invocation. Format 3 snapshot diffs skip matching Merkle pages and stop at the requested change count. Graph indexing and queries still materialize complete projections.

### Format 3 manifests

Each snapshot commits one root hash in the same SQLite transaction as its new
pages and object references. A leaf holds up to 16 ordered path, file digest,
size and executable entries. An internal page holds up to 16 child hashes with
inclusive first and last paths. Each page is compact JSON, capped at 4 MiB and
identified by SHA-256 over the bytes `onedp-manifest-v1`, a NUL byte and the
encoded page. Readers verify the hash of every page they load. On a hash match
during capture, the writer checks the stored bytes before reusing the page.

Capture still scans and hashes every file. It sorts observed paths in a
temporary SQLite table keyed by path. Each sort record stores the object's
integer ID, observed size and mode. The ordered scan looks up the digest in the
object catalog and passes one entry at a time to the page builder. The main
catalog's page-cache target is 512 KiB. The temporary index has a 128 KiB
page-cache target and spills to private temporary storage as needed. After at
least four entries, a hash of the level and last path can end a page early.
This lets boundaries realign after an insertion or deletion. A content or mode
change leaves all path boundaries in place. A no-op capture reuses the same
root and adds zero manifest pages. Each snapshot still adds a snapshot record
and a root reference.

Lineage and restore walk the pinned root in path order, loading a page at a
time and retaining pending siblings at each level. Each read hashes and decodes
the page directly from SQLite’s buffer before advancing the query. Exact restore follows the
child range containing its path. Snapshot diff compares pending ranges on both
sides and skips equal child hashes. A limited read verifies the pages it visits.

### Graph indexes

Graph indexing compares the requested snapshot root with the last indexed
working manifest. Shared subtree hashes let the graph skip unchanged paths.
The graph database keeps one working path index on disk. Each indexed snapshot
pins a version of its discovery, interoperability and dataset components.
See [graph storage and rebuild](onedp-graph.md#rebuild-the-graph) for recovery
and work limits.
