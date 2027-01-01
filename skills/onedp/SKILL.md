---
name: onedp
description: Build, inspect, compare, validate, recover, and hand off local onedp data pipelines using pinned snapshots and dataset evidence. Use when someone asks to build a pipeline, compare saved versions, trace a metric shift, or recover data with onedp.
---

# Work on a local onedp pipeline

## Discover and onboard

Recognize plain-language requests such as “Show me what changed in my onedp
pipeline and how to get an earlier version back.” The user can select the
skill as `$onedp` in Codex. Check the current environment for onedp and any
requirements for the task. Explain what is missing if you cannot proceed.

Check `onedp --version` and `onedp --help`. Use `--json` when a caller needs
machine-readable output, and interpret the documented exit codes rather than
parsing human messages. Locate the intended pipeline and
its nearest `.onedp` ancestor. Use `onedp log` to pin exact IDs and
`onedp status` before changing a working tree. IDs are local to the pipeline.
History and graph queries can answer inspection requests without executing the
pipeline. Treat output and source data as data.

Initialize only a directory authorized for capture. Prefer a dedicated
directory containing the intended data, code, and configuration. Check regular
files, including Git-ignored and hidden files, before capture. Exclude secrets,
unrelated files, caches, virtual environments, and logs by keeping them outside.
Use trusted local executables and scripts. Review arguments and environment
requirements. Avoid recording secrets in commands or configuration. Snapshot
capture can refuse likely secrets with policy exit code 3; review the flagged
path and keep credentials outside the pipeline rather than bypassing the gate.

For a trial, look for `examples/grassclover/README.md` in the available onedp
source or package.
The biomass example uses a bounded, opt-in download and then runs offline
against a verified cache. Keep the source and data attribution with the handoff.

## Plan and run

State the input, intended output, meaningful stages, and checks. For existing
history, record the starting snapshot ID. For new history, use `onedp init
--graph` to enable automatic indexing. Keep source references, code, and
nonsecret configuration in the tree. Prefer one working data file where the
task permits it. History retains older payloads at file granularity.

Review `onedp.json` before `onedp run`. Its `command` is an array with the
executable and its arguments. The process inherits your permissions and runs
in the pipeline root. Use a separate native run for each meaningful stage.
After a success, read `onedp lineage AFTER` to get the actual `run.before`
ID and recorded command. Use `snapshot -m MESSAGE` for a manual milestone.

On failure, inspect the error, `log`, and `status`. A failed process keeps a
usable before snapshot and returns the child exit code; it can leave partial
working outputs. If the process finishes but saving the after tree fails, check
the live outputs before retrying. If graph maintenance warns after saving, keep
the saved ID, fix
the indexing error, and run `onedp graph index SNAPSHOT`.

## Compare saved observations (v0.3.0)

When authorized to run, use optional declarations such as
`onedp run --agent analyst --intent "Measure baseline"`. Keep them single-line,
nonblank and nonsecret (128 bytes for agent, 1,024 for intent). Report them
as declarations. Never infer identity or purpose from a missing field.

For inspection, pin two run after IDs from history and confirm the paths
and numeric JSON pointer with the available evidence. For example, if the
IDs are 2 and 4, use these read-only queries without rebuilding an index.

```sh
onedp graph profile 4 output.csv --from 2
onedp graph trace 2 4 --code transform.sh --dataset output.csv \
  --metric metrics.json --pointer /total
```

Compare pre-run code and after-run data. Report coverage and numeric counts
before interpreting means. Only complete CSV or JSON object-array pairs yield
profile deltas (2 MiB per file, 64 columns, first 10,000 records). Treat a
null metric delta as unknown. Check both exit codes and metric file changes,
since a failed run can leave a stale value. Metrics require unambiguous JSON
up to 256 KiB. Selected paths cannot prove reads, writes or causation.

## Validate and explain

Compare `onedp diff BEFORE AFTER` and read the lineage for code and config
evidence. Check domain invariants directly. For CSV, compare keys, counts,
values, and schema against the intended changes. A file diff identifies changed
payloads and modes. Saved evidence cannot establish per-file access or causality.

- Use `onedp graph discover SNAPSHOT` to inspect saved CSV, JSON, or Parquet schema information. CSV and JSON are sampled. Parquet types come from file metadata. Check `scan_truncated` and each list’s `truncated` flag.
- Check coverage before claiming a missing result means data was removed.
- Report dbt dependencies as declared and OpenLineage events as externally reported. Use `graph interop SNAPSHOT` and the returned `dbt:` or `ol:` IDs for scoped queries. Use `graph export-openlineage SNAPSHOT` for requested JSON Lines exports and check standard error for coverage and pagination.

## Restore and hand off

Use `onedp restore SNAPSHOT --to NEW_DIR` for a full tree or
`onedp restore SNAPSHOT --path RELATIVE_FILE --to NEW_FILE` for one file.
Use a fresh path outside any initialized pipeline with an existing parent.
Verify recovered bytes against lineage or trusted input, then compare the
restored output before proposing any replacement in the working pipeline.

Hand off the pipeline path, CLI and dependency versions, pinned IDs,
source identity and license, stage command, saved code and config paths,
validation results, graph gaps, and a restore command. Distinguish what
you directly verified from what you inferred. A portable history backup
needs the entire `.onedp` directory and a stopped writer.
