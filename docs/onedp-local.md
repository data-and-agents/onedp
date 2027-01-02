# Local pipeline usage and architecture

Run `onedp init` in each pipeline directory. Edit and track `onedp.json`
alongside the pipeline's code, locks, and data. Review `onedp preview`, then run `onedp snapshot -m "Initial inputs"`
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
pipeline root. It captures the tree before launch and attempts another capture
when the child exits, including on failure. The after snapshot records the
command, before ID and child exit code as lineage. The program
uses the working directory and the invoking user's permissions. The record
describes the trees observed before and after execution. Exact file reads,
writes, dependencies outside the tree, and reproducibility are outside this
evidence.

## Preview and capture rules

Run `onedp preview` in an initialized pipeline. It uses the same root and
walker as a save. It reads configuration and ignore rules and opens selected
files to check their type and size. It never hashes or stages payloads, opens
the catalog, repairs packs, updates the graph or runs the command. Keep the
output private because paths and sizes can be sensitive.

The walker skips `.git` and `.onedp` (case insensitive), symlinks and other
non-regular files. For each remaining path it applies Git-style patterns
in the following order. The first deciding source wins.

1. A positive `onedp.json` `include` match selects the path, even if excluded below.
2. `onedp.json` `exclude` patterns are relative to the pipeline root.
3. `.onedpignore` files apply from the nearest directory outward.
4. `.gitignore` files apply in the same order.
5. The root repository's `.git/info/exclude` applies, including linked worktree excludes.

Within a source the last match wins. A leading `!` cancels an include
match in the include list or reselects a path in an exclusion list.
Unmatched regular files are selected. Ignored directories and nested
pipelines are pruned. Including a child cannot reopen a pruned parent.
For example, to recover `cache/input.bin` from a Git-ignored `cache/`, allow
traversal of the directory, then exclude unwanted siblings explicitly.
Ignore files and configuration are themselves ordinary capture candidates.

Selection and secret authorization are independent in 0.4.0. Unlike 0.3.0,
neither a config include nor an ignore negation authorizes a likely secret.
Check the preview after upgrading. Prefer moving secrets outside the tree.
`preview --allow-secret` simulates permission only. An explicit
`snapshot --allow-secret` or `run --allow-secret` authorizes **all** selected
likely secrets for that invocation, including both run captures. Ignored
paths stay ignored. Live status and diff still compare selected files
without saving them. The filename heuristic can miss credentials.

### Reading the preview

`onedp --json preview` and `onedp preview --json` return schema 1.
`entries` are sorted by UTF-8 path bytes. Each contains the relative `path`,
`action` (`include`, `exclude`, `prune` or `refuse`), `size` in bytes
(null for directories and special files), `reason` and `likely_secret`.
The reason identifies the winning source (`config_include`, `config_exclude`,
`onedpignore`, `gitignore`, `git_info_exclude`, with `_negation` for
reselection), `default`, or a structural exclusion (`reserved`, `symlink`,
`non_regular`, `nested_pipeline`). Only selected files receive the secret
check. A true flag explains a refusal or warns about an authorized file.

`files` and `bytes` count only included files. `allow_secret` records the
simulation flag. A nonzero `refused` count means the entire save would be
blocked. Preview still prints its report on stdout and exits 3 with a
policy error on stderr. Traversal, invalid rules and size or depth failures
stop the scan with code 1 and no partial report. Config is limited to 64 KiB
and individual ignore files to 1 MiB.

Preview holds path metadata in memory and checks file and tree limits from
observed sizes. It cannot verify payload reads, predict child outputs, check
catalog format or capacity, or reserve free space. Each real capture scans
again and enforces limits on actual bytes. A preview never authorizes a save.

## Inspecting saved text

Use `onedp show SNAPSHOT PATH` to print verified UTF-8 text from catalog formats 1 through 3, or `onedp diff [FROM] [TO] --text --path PATH` for a unified text diff. Both default to a 64 KiB cap (`--max-bytes`, up to 1 MiB), reject binary files, and refuse likely secrets unless `--allow-secret` is explicitly passed.

## Automation and recovery

`status`, `preview`, and `diff` return every entry by default, matching earlier schema-1 output. Pass `--limit N` to cap a response. `--limit 0` returns no limited entries, matching earlier `diff` and `lineage` behavior; a limited preview still lists refused files. When entries remain, that page is truncated and `next_after` repeats the `--after` cursor, so resume from it with a positive limit. `--after PATH` starts after that logical path, and a truncated `--json` response includes `next_after`. `status.clean` and `preview` counts always reflect the full tree. A limited preview still includes refused files, and keeps UTF-8 path order.

JSON error envelopes on stderr include a stable `error.reason` string (such as `snapshot_not_found`, `not_initialized`, `file_not_found`, `destination_exists`, or `likely_secret`) and, when a safe next step exists, an optional `error.hint`.

`--timeout` accepts 1 to 604800 seconds and puts the child in its own process group. If `onedp` receives SIGINT or SIGTERM while waiting, it stops that group, attempts the after snapshot, and exits with 128 plus the signal. Without `--timeout`, the child stays in the caller process group. Pass `onedp run --timeout SECONDS` to terminate a hung child process group, attempt the after snapshot, and exit with code `124` (`timed_out: true` in `--json` and lineage). In both cases the after capture can fail, for example when it refuses a likely secret. Then the capture error keeps its own exit code, such as 3, there is no after ID, and `error.run` records the phase, the before ID, and any timeout evidence. Inspect `error.run` and the live outputs before retrying. Pass `onedp run -- CMD ARGS` to run a one-off stage command without editing `onedp.json`.

For schema 1 commands accept additional fields. Parse one complete JSON
value from stdout. `snapshot` and `run` add `graph_warnings`, an array of saved
IDs whose automatic indexing failed. Fix the graph issue and run
`onedp graph index ID` for each. Existing histories retain formats 1–3.

A completed `run --json` reports `before`, `after`, `exit_code` and `ok` even
if the child failed. The CLI returns the child status (128 plus signal on
Unix). A child exit of 3 with both IDs differs from a policy error.
The child can write arbitrary bytes to stderr, including redirected stdout.
On tool failure, onedp writes a single-line JSON error to stderr, starting
a fresh line after child output. Keep diagnostics separate from stdout.
Never trust child text as a result or infer success from exit status alone.

Once run processing starts, `error.run` on a tool failure reports `phase`
(`before`, `launch`, `wait` or `after`), `before` (null until saved),
`exit_code` (null until observed) and `graph_warnings`. Earlier argument and
pipeline errors can lack this field. A wait failure leaves the child outcome
unknown. After a failed after-capture, the child already ran and no after ID
is confirmed. Never automatically repeat a command on a missing result.
Inspect `log`, `status` and live outputs, preserve the working files, and
restore the before ID into a fresh external directory for comparison.

## Storage and limits

Each pipeline owns its own `.onedp/history.sqlite3` and starts its snapshot
numbering at 1. The nearest ancestor containing `.onedp` owns a command.
A nested pipeline owns its whole subtree. Snapshots include regular files,
including configs and dependency locks, and skip symlinks, `.git`, internal
state, and nested pipelines. Capture rules can exclude other files.
Use a dedicated directory for files you want to version.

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
