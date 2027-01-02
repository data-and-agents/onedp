# onedp v0.4.0 developer preview

Run `onedp preview` or `onedp preview --json` in an initialized pipeline
before a save. Review file sizes, selection reasons, pruned directories
and policy refusals. Preview reads metadata and rules without saving,
running a command or opening history. Each save rechecks the live tree.

- **Policy change from 0.3.0** — config includes and ignore negations can
  select Git-ignored files but no longer authorize likely secrets. Review
  existing pipelines before running them. Prefer moving secrets outside
  capture. Only `--allow-secret` on the saving command overrides refusal.
- Schema 1 adds `graph_warnings` to snapshot and run results and phase,
  saved ID and child status to run errors when available. Check the result
  even when the process exits 3. Avoid automatic retries after execution.
- Existing catalog formats, CLI exit meanings and capture limits are
  unchanged. See [capture rules and recovery](docs/onedp-local.md).

See [installation](README.md#install-the-cli) for Apple Silicon macOS,
x86-64 Linux musl, source and agent skill instructions. The macOS binary
is ad hoc signed and has no Apple notarization. See [source provenance](PROVENANCE.md)
and the dependency notices in `notices/`.
