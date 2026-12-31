# Changelog

## 0.1.0 draft

- Add local pipeline initialization, numbered file snapshots, status, log, and paginated diffs.
- Restore a full snapshot or a single file. Verify stored content and restore the owner executable bit.
- Record before and after snapshots for a successful command from a trusted `onedp.json`.
- Discover schema information in saved CSV, JSON, and Parquet files. Query historical entities, source evidence, relationships, and one-hop impact.
- Import saved dbt v12 manifests and supported OpenLineage RunEvents. Export supported RunEvent fields as local JSON Lines.
- Include synthetic examples, the onedp skill for Codex, and Apache-2.0 source notices and contribution guidance.
- Check shell fallback values, including nested expansions, in the source release scanner.
