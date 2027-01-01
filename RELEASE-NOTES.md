# onedp v0.2.0 developer preview

This developer preview includes the changes merged into `main` since v0.1.0.
It adds ignore-aware capture, a likely-secret policy gate, machine-readable
JSON output, stable exit codes, and improved failure handling for pipeline
runs.

- Snapshots respect Git ignore rules, including worktree gitdir excludes.
- A likely-secret check can refuse a snapshot with policy exit code 3.
- `--json` emits schema version 1 output for supported commands; pipeline
  stdout is redirected so command output cannot corrupt the JSON response.
- Failed pipeline commands keep the before snapshot and return the child exit
  code, including signal termination on Unix.
- Invalid arguments in JSON mode produce JSON errors, and a closed stdout pipe
  exits quietly.
- CI now checks stable Rust, the 1.89.0 minimum supported version, and
  dependency advisories.

See the [installation guide](README.md#install-the-cli), [machine-readable
output and exit codes](README.md#machine-readable-output-and-exit-codes), and
[local storage and execution](docs/onedp-local.md). This is a developer preview;
its binaries are not notarized by Apple. See [source provenance](PROVENANCE.md)
and the dependency notices in `notices/`.
