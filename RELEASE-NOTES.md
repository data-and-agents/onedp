# onedp v0.3.0 developer preview

Compare two saved pipeline runs without rerunning the command or building
an index. The [worked example](docs/onedp-graph.md#trace-a-metric-shift)
shows how to inspect a total that doubled while the script stayed unchanged.

- `graph profile` summarizes a saved CSV or JSON array of objects. Add
  `--from` to compare rows, inferred types, missing counts and means.
  Only complete pairs produce deltas. Files are limited to 2 MiB and 64
  columns, with at most 10,000 records examined.
- `run --agent NAME --intent TEXT` records optional, unverified declarations
  in history, lineage and traces. Older runs have no declarations.
- `graph trace` compares pre-run code and after-run datasets alongside
  a numeric JSON value selected by pointer. Missing or ambiguous metrics
  and files over 256 KiB give a null metric delta. Inspect exit codes and
  file changes for stale results. The selected paths cannot establish cause.

See [installation](README.md#install-the-cli) for Apple Silicon macOS,
x86-64 Linux musl, source and agent skill instructions. The macOS binary
is ad hoc signed and has no Apple notarization. See [source provenance](PROVENANCE.md)
and the dependency notices in `notices/`.
