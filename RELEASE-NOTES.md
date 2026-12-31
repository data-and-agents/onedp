# onedp v0.1.0

onedp saves local data pipeline snapshots and restores saved files to a fresh
path. Use `onedp run` to capture a configured command's inputs and outputs,
then use `log`, `lineage`, and `diff` to inspect the saved evidence.

- New pipelines store payloads in content packs. Identical payloads share one
  stored copy within a pipeline.
- Optional graph indexing tracks dataset schemas and relationships by
  snapshot. Graph commands can use dbt and OpenLineage evidence.
- The onedp skill guides inspection, validation, recovery, and handoff in
  Codex. The GrassClover example walks through a local biomass pipeline.

The [installation guide](README.md#install-the-cli) downloads and checks the
binary archive in a terminal. The Apple Silicon binary has an ad hoc signature
and no Apple notarization. If macOS blocks execution,
[build from source](README.md#install-from-source).

See the [local storage limits](docs/onedp-local.md). The CLI and skill use
[Apache-2.0](LICENSE). See [source provenance](PROVENANCE.md) for attribution.
