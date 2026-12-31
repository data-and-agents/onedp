# Integrations

onedp reads saved artifacts from dbt and OpenLineage. Use these integrations
to compare declared dependencies or reported runs across snapshots.

SQLite stores onedp history locally. CSV, JSON, and Parquet are files that
onedp can inspect. onedp has no live database connectors.

## Supported inputs

Place artifacts in an initialized pipeline and save a snapshot. The allowed
filenames can appear under any path owned by the pipeline.

| Artifact | Names | Schema |
| --- | --- | --- |
| dbt manifest | `manifest.json` | [dbt Manifest v12](https://schemas.getdbt.com/dbt/manifest/v12.json) |
| OpenLineage RunEvents | `openlineage.json`, `openlineage.jsonl`, or `openlineage.ndjson`. A suffix after `openlineage-` is also accepted. | [OpenLineage 1-0-5](https://openlineage.io/spec/1-0-5/OpenLineage.json) and [OpenLineage 2-0-2](https://openlineage.io/spec/2-0-2/OpenLineage.json) |

Use `onedp init --graph` to index snapshots automatically. Otherwise, run
`onedp graph index SNAPSHOT` for each saved snapshot you want to query.

## Query pinned evidence

```bash
onedp graph context 1
onedp graph interop 1 --limit 100
onedp graph explain 1 "$entity_id"
onedp graph neighbors 1 "$entity_id"
onedp graph changes 1 2
onedp graph impact 1 2 "$entity_id"
```

Use an entity ID from `graph interop` for `explain`, `neighbors`, or `impact`.
Context returns counts. Interoperability queries expose paths, source digests,
status, and graph facts in bounded lists. Check each list's `truncated` field.
An older graph projection can still answer its original queries. Run
`onedp graph index SNAPSHOT` to add interoperability evidence for that
snapshot.

A dbt edge is a **declared dependency**. The importer reads
`nodes[*].depends_on.nodes` and the resource IDs in `nodes` and `sources`.
The resource ID includes the manifest path, the dbt project ID or name when
available, and the resource's `unique_id`. This keeps equal resource names
in separate manifests distinct. Missing dependency targets get unresolved
resource records. Missing or malformed dependencies are reported as gaps.
Manifest SQL, macros, and other resource collections are outside this import.

An OpenLineage event is **externally reported evidence**. The importer reads
a JSON object, a JSON array, or one JSON object per line, according to the file
extension. A job or dataset ID uses its kind and exact namespace and name.
A run ID uses its job identity and reported UUID. The importer accepts the
published `#/$defs/RunEvent` schema pointer and the older
`#/definitions/RunEvent` spelling used by clients. It validates the supported
fields, including the producer URI, run UUID, event time, lifecycle enum,
and dataset keys. It preserves absent input, output, or lifecycle fields
as gaps in the report. Run explanations count reported starts and terminal
events. These counts describe the imported evidence.

An event ID hashes the normalized supported fields. The importer sorts and
deduplicates input and output dataset keys and uses canonical UUIDs and
schema pointers. Repeated normalized events share an ID and retain links to
each containing artifact. Distinct reports about one run remain separate.
Shared names alone do not connect dbt resources, local files, and OpenLineage datasets.

`changes` compares the observed entities and edges at both snapshots.
A removed observation can reflect changed, missing, or partial source
evidence. Use source status and the pinned snapshots to interpret it.
`impact` reports changes to the selected entity and its direct edges.
Event comparisons include the number of source paths and a fingerprint of
the full path set. Use `explain` to inspect the source paths for a snapshot.

## Export reported RunEvents

```bash
onedp graph export-openlineage 2 > ../openlineage-export.jsonl
```

Each line is one RunEvent for the original schema version, with its canonical
schema pointer. Export includes the reported producer, event time, run,
job, and any supported lifecycle or dataset fields. It drops facets and
extension fields. It orders events by reported time and then event ID.
Use `--limit` and `--offset` to page through the pinned export. Standard error
reports the next offset and any source coverage gaps, including stripped
facets or extension fields. A dbt-only graph
produces zero RunEvents. Export writes to standard output and does not
publish anything to a service.

## Limits and rebuild

The importer checks at most 16 recognized artifacts per snapshot, 8 MiB per
file, and 32 MiB total. It checks up to 4,096 dbt resources per manifest and
256 dependencies per resource. It checks up to 512 OpenLineage events per
artifact and 32 datasets per event direction. Names and identifiers are
bounded. The importer reports invalid input, unsupported schema versions,
unresolved references, stripped extensions, and limit hits. It validates a
subset of each schema. Full schema validation, dbt execution artifacts and
OpenLineage job and dataset events are outside this scope.

Extraction is cached by artifact digest, format, and extractor version.
Indexing reads only saved snapshot objects and never follows schema URLs
or executes artifact contents. Run `onedp graph index SNAPSHOT --rebuild` to
refresh cached extraction from the same saved evidence.
