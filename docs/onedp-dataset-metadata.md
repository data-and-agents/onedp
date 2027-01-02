# onedp dataset metadata v1

A saved UTF-8 JSON artifact has the exact envelope `{"schema_version":1,"datasets":[...]}`. Each dataset is a record keyed by the pair `namespace`, `name` (case-sensitive ASCII identifiers, 1–64 characters each, letters, digits, dot, underscore or hyphen). Namespaces are assigned by the pipeline owner. The CLI imports only explicitly configured saved paths and never connects to the source. Reject duplicate JSON keys, duplicate dataset identities within the snapshot, unknown versions and unsafe paths. The artifact limit is 8 MiB and the total import limit is 32 MiB per snapshot.

The dataset record requires `namespace`, `name`, `source`, `coverage` and `partitions`. Optional fields are `schema`, `key`, `metrics`, and `producer`.

- `source` has `kind` (file, postgresql, mongodb, object_storage, or other) and `locator` (a stable, credential-free source name). File locators are pipeline-relative paths. Remote locators are opaque labels rather than connection strings. Scope comparison and token reuse to the dataset identity and this exact source pair.
- `coverage` is complete, partial, or unknown. Complete asserts that the inventory lists every partition present in the observed version. Partial or unknown inventories cannot establish deletions or exact version equality.
- `partitions` is an array of complete records with `id`, `token`, and `strength`. The ID is stable in the source scope. Token strength is exact or opaque. Exact asserts that an unchanged token binds the same immutable content for that partition. Examples are a content digest and an immutable provider version ID in its source scope. An opaque token is useful evidence for the caller but cannot establish content equality. Tokens must contain no raw cursor or credentials. Different exact tokens establish different versions, but may identify independently stored equal bytes. Keep comparisons at the version-evidence level.
- `schema` has its own `coverage` and `fields`. Each field has `name` and `type`, and optional Boolean `nullable`. Use source-specific type names where necessary.
- `key` has ordered `fields` and `coverage`. Complete asserts producer-verified non-null uniqueness across the observed data. Unknown records a declaration without a uniqueness claim.
- `metrics` is an array of records with `name`, `unit`, `definition`, `coverage` and `value` (finite JSON number or null). The exact definition string acts as a versioned name for the calculation. Compare only compatible names, units and definitions with complete coverage and numeric values.
- `producer` is either `{"kind":"dbt","manifest":"target/manifest.json","unique_id":"model.demo.summary"}` or `{"kind":"declared","id":"my_transform"}`. The saved manifest path and resource unique ID must resolve within the same snapshot. A producer declaration is separate from recorded run and reported execution evidence.

## Partition inventory and incrementality

Order is immaterial for partition IDs. Reject duplicates, even if tokens agree. For exact version equality require complete coverage and all exact tokens. Canonically sort the set by ID before encoding or hashing. Scope reuse by dataset identity, source kind and locator, partition ID and token. Retain coverage and provenance even when content parts are shared. Partial or opaque evidence receives a snapshot-scoped observation identity. Complete empty inventories represent an observed empty dataset.

The v1 interchange carries full inventories. It does not carry cursor deltas. Producers can update an inventory from a change feed and emit a complete inventory when continuity is known. On cursor loss, emit partial coverage until reconciled. The CLI may reuse unchanged exact parts between inventories without opening payloads. Full inventories cost O(P) metadata. Metadata-only imports contain no dataset bytes and promise no restore. The G5 storage implementation can persist shared parts separately; its private disk layout does not change this interchange.

### Local partition inventories

Declare the inventory in the saved `onedp-graph.json`. Each partition ID names one file within the dataset's stable source scope.

```json
{
  "dataset_sources": {
    "schema_version": 1,
    "partitioned_files": [{
      "namespace": "sales",
      "name": "orders",
      "locator": "warehouse/orders",
      "partitions": [
        {"id": "jan", "path": "warehouse/orders/january.csv"},
        {"id": "feb", "path": "warehouse/orders/february.csv"}
      ]
    }]
  }
}
```

The declaration defines the membership of this dataset. A declared path missing from the snapshot makes the inventory partial and appears in `observation.missing_partitions`. To record an intentional removal, remove its entry from the declaration and capture all remaining files. To rename a file, change its path and retain its partition ID and dataset locator. Capture computes the saved file digests. The partition index reads those digests from the catalog, so even a clean rebuild requires zero partition payload reads for this projection. Existing discovery or schema commands can independently sample supported formats.

Run `onedp graph datasets 2 --id dataset:sales:orders --from 1` to compare pinned inventories. The command orders changes by partition ID. A missing ID establishes removal only with complete later coverage, and establishes addition only with complete earlier coverage. Opaque evidence gives an unknown comparison for a shared ID. A changed source locator starts a new comparison scope. Partial inventory coverage still permits comparing individual exact tokens observed on both sides.

The graph transaction stores immutable evidence and an ordered list of references for each new version before publishing the snapshot pin. Full inventories cost O(P) metadata and a changed version needs O(P) references. Exact parts can be reused across snapshots in either index order. Partial inventories with exact entries can reuse those entries. Opaque entries have snapshot-scoped identities. Limits are 4,096 entries per inventory, 100 local inventories, and 64 KiB per graph config.

Partition tokens describe versions. The partition comparison reports row comparison as unavailable and the incremental metric as null. This profile inspects zero rows and allocates zero row-sort spill. The separate metric comparisons operate on complete, compatible values supplied at dataset scope. A future row comparison would require verified, globally unique non-null keys across both complete observations.

## Required metadata segments

Use version 2 of the saved `dataset_sources` declaration for a snapshot that
requires several metadata artifacts to be indexed together. Each segment is a
v1 artifact. Declare its saved byte length and number of dataset records.

```json
{
  "dataset_sources": {
    "schema_version": 2,
    "metadata": [
      {"path": "inventory/east.json", "records": 250, "bytes": 43033},
      {"path": "inventory/west.json", "records": 180, "bytes": 31560}
    ]
  }
}
```

Provide 1–40 distinct saved paths with 1–256 records and at most 8 MiB each.
The snapshot allows 32 MiB of metadata and 10,240 declared datasets including
local files and partition inventories. Their existing individual limits apply.
Indexing checks the declared and saved lengths before reading segment bodies.
A missing or invalid segment, count mismatch, exceeded limit or repeated
dataset identity fails the graph index transaction. Previously published pins
remain readable. Correct the saved inputs in a new snapshot, or retry indexing
the same snapshot after repairing access to its saved objects.

Older clients require the v1 path list (up to 16 artifacts). After upgrading,
run `onedp graph index SNAPSHOT --rebuild` for a v2 config previously indexed
by an older binary.
