# Inspect saved dataset evidence

Run `onedp graph discover SNAPSHOT` to inspect schema information from saved
CSV, JSON, and Parquet files. CSV and JSON schemas come from samples. Parquet
types come from file metadata. Check `scan_truncated` for a limited scan and
`truncated` for a limited result list.

Use exact snapshot IDs when comparing versions. The graph reads saved bytes.
If an input was missing or only partly read, restore and compare the files
directly to verify what changed. See [integrations](onedp-interoperability.md)
for tool-specific inputs and outputs.

## Rebuild the graph

Discovery can inspect saved files without an index. Other graph queries need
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
