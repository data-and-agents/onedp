# Inspect saved dataset evidence

Run `onedp graph discover SNAPSHOT` to inspect schema information from saved
CSV, JSON, and Parquet files. CSV and JSON schemas come from samples. Parquet
types come from file metadata. Check `scan_truncated` for a limited scan and
`truncated` for a limited result list.

Use exact snapshot IDs when comparing versions. The graph reads saved bytes.
If an input was missing or only partly read, restore and compare the files
directly to verify what changed. See [integrations](onedp-interoperability.md)
for tool-specific inputs and outputs.

## Trace a metric shift

Start in an empty directory with onedp v0.4.0, a POSIX shell and awk.
This pipeline copies a column of whole numbers and saves their sum.
In an existing history, use the after IDs from `onedp log` instead of 2 and 4.

```sh
onedp init
printf '%s\n' '{"command":["sh","transform.sh"]}' > onedp.json
printf 'value\n2\n4\n' > input.csv
cat > transform.sh <<'SH'
set -eu
cp input.csv output.csv
awk 'NR > 1 {s += $1} END {printf "{\"total\":%d}\n", s}' output.csv > metrics.json
SH
onedp run --agent analyst --intent "Measure baseline"
printf '6\n' >> input.csv
onedp run --agent analyst --intent "Include a third observation"
onedp graph profile 4 output.csv --from 2
onedp graph trace 2 4 --code transform.sh --dataset output.csv \
  --metric metrics.json --pointer /total --human
```

The profile shows two rows becoming three and the mean rising from 3 to 4.
The trace shows a total of 6 followed by 12, a delta of 6. Both commands
exited successfully and the saved pre-run script stayed the same.

Omit `--human` for graph JSON. Each run links its before and after snapshots
to the selected code and dataset versions. A metric edge identifies the
after snapshot, JSON pointer and observed number. `code_changed` compares
the two pre-run versions, including executable mode. The profile compares
after versions. Deltas subtract the first value from the second.

Check `exit_code`, `metric_file_changed` and the saved versions first.
A failed run can leave an old score in place. A changed file can retain the
same score. The delta compares saved observations even after failure.
Missing files have no version. Missing, invalid, nonnumeric or oversized
metrics yield a null delta. Select a numeric field with a slash-prefixed JSON
pointer. Escape a literal tilde as `~0` and a slash as `~1`. Duplicate keys
anywhere in a JSON document make that metric or profile unknown.
Each metric file is limited to 256 KiB. Numbers use floating point.

The selected paths express the caller's hypothesis. The trace cannot establish
which files a process read or wrote, or what caused a change. Agent and intent
are optional, unverified declarations on one after snapshot. They appear in
history, lineage and traces. Use single-line, nonblank text up to 128 bytes
for the agent and 1,024 for intent. Omit sensitive information. The CLI does
not infer declarations from prompts or the environment. Existing command
recording still applies. Older runs have no declarations.

### Profile limits

Profiles read only requested saved versions and store no additional data.
Choose a headered `.csv` with data rows or a `.json` array of objects.
A complete profile reports rows, inferred field types, missing counts and
numeric counts, minima, maxima and means. CSV inference treats finite numeric
strings as numbers and lowercase true and false as booleans. Quoting cannot
recover writer types. Empty CSV fields, absent JSON keys and nulls count as
missing. Nested values contribute their type only. Compare numeric means
alongside numeric counts. Column names and aggregates may be sensitive.

Each file is limited to 2 MiB and 64 distinct columns with nonblank names
up to 128 bytes. Larger files, unsupported shapes and missing data give
unknown coverage. CSV parsing follows the csv crate's permissive quoting
rules. JSON parsing loads the bounded document. Profiles examine at most the
first 10,000 records. Partial profiles give a sample count, with no estimate
for the rest. Only complete pairs have row, inferred schema, missing count
and mean deltas. Integrity errors stop the query.

## Rebuild the graph

Discovery, profile and trace work without an index. Other graph queries need
an index for each selected snapshot. Use `onedp init --graph` to index new
snapshots automatically or run `onedp graph index SNAPSHOT`.

Run `onedp graph index SNAPSHOT --rebuild` to refresh extraction from saved
bytes. To reset the whole graph, stop writers, move `.onedp/graph.sqlite3` out
of `.onedp`, and index the snapshots you need again. The snapshot catalog and
saved payloads supply the evidence.

## Install the Codex skill

Follow the [README skill setup](../README.md#set-up-the-agent-skill) to
install the CLI and skill. In Codex, select `$onedp` in a new session.
You can also ask for help directly.

> Compare two saved versions of my onedp dataset. Show what changed and tell me where the evidence is incomplete.

## COCO configuration and context

The existing dataset and entity lists in `graph context` cover COCO. Use
`graph discover` for saved file schemas and `graph interop` for dbt and
OpenLineage. Use `graph profile` and `graph trace` for on-demand comparisons.

`config_status: missing` means the snapshot has no `onedp-graph.json`.
A tabular project can have schema and interoperability evidence without
that file. A COCO project can declare its annotation JSON and image root:

```json
{"datasets":[{"id":"images","annotations":"instances.json","images":"images"}]}
```

A configured mapping can appear in discovery before the annotation source
has been validated. Check the annotation source status in context.

## Inspect versioned datasets

Save a file declaration or a metadata artifact with the pipeline. This example
adds a local CSV and a separately produced metadata artifact to the same graph.

```json
{
  "dataset_sources": {
    "schema_version": 1,
    "files": [{"namespace":"demo","name":"orders","path":"orders.csv"}],
    "metadata": ["observations.json"]
  }
}
```

Index the snapshot, list dataset IDs with `onedp graph datasets SNAPSHOT`, and
inspect one with `onedp graph datasets SNAPSHOT --id dataset:demo:orders`.
Add `--from BEFORE` to compare the version with an older indexed snapshot.
Use `--after ID` to continue a truncated list. A dataset may appear with
unknown coverage when its file is missing. Imported observations identify
their saved artifact. The [metadata format](onedp-dataset-metadata.md)
describes key, schema, metric, and partition coverage.

Dataset inspection resolves an explicit dbt producer against resources from
the saved manifest. An unresolved declaration retains its source. The
recorded execution link identifies the run's before and after snapshots,
exit code, and observed version of the dataset file or metadata artifact.
A run can leave an unchanged or missing file. These links describe saved
observations and do not attribute writes or causation to the command.

Declare file metrics with a name, unit, definition, saved path and JSON
pointer. The graph compares numerical values only when both observations
have complete metric coverage and matching names, units and definitions.

An unsupported or invalid `dataset_sources` section is reported in the
dataset source list. A valid COCO configuration in the same file still
applies. A declared CSV key that names absent columns in a known header
has `status: invalid` and lists the missing fields.

A dbt producer resolves only when the saved manifest project name matches
the package component of the declared unique ID. If a failed run changed
the saved dataset and left a metric file's contents unchanged, inspection
retains the number as `saved_value`, marks its freshness stale and leaves
the comparison delta null.
