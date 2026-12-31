# onedp 0.1.0 draft release notes

onedp saves numbered snapshots of local pipeline files in SQLite. You can compare saved trees, restore a file or full tree, and query evidence from saved datasets. The Cargo manifest disables publication.

- The installed CLI operates offline. [Copy the source install prompt](guide.html#install).
- [Copy the local verification prompt](guide.html#verify) to check snapshot comparison and recovery with synthetic data.
- Discover schema information in saved CSV, JSON, and Parquet files. The packaged Codex skill uses the same CLI.
- Inspect saved dbt manifest declarations and externally reported OpenLineage RunEvents. See [Integrations](integrations.html) for inputs, outputs, and limits.
- Work within the local format limits. Capture requires a stable tree. Interpret graph results with coverage and truncation in view.

The source carries Apache-2.0, the project NOTICE, and third-party notices. The release checklist tracks approval, provenance, rollback, and distribution readiness.
