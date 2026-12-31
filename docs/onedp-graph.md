# Query COCO snapshots with onedp

## Set up a dataset

Run the commands from an initialized pipeline. Save a file named
`onedp-graph.json` in the pipeline root.

```json
{
  "datasets": [
    {
      "id": "demo",
      "annotations": "annotations/instances.json",
      "images": "images"
    }
  ]
}
```

`annotations` names a COCO instances JSON file relative to the pipeline root.
`images` names the directory that COCO `file_name` entries are relative to.
Use `"images": "."` when the entries are relative to the pipeline root.
Keep the config, instances JSON, and image files in the pipeline snapshot.
Use a distinct dataset ID for each dataset and keep that ID across snapshots.
Dataset IDs use up to 64 ASCII letters, digits, underscores, or hyphens.

Run `onedp snapshot -m "Original COCO data"` and keep the printed snapshot ID.
Run `onedp graph index SNAPSHOT` with that ID.

After updating your data, add any declarations for the new snapshot to its
dataset config. For example, add the following field to declare an operation on
each of two images.

```json
"transformations": [
  {"image_id": 1, "kind": "horizontal_flip"},
  {"image_id": 2, "kind": "color_update"}
]
```

A declaration applies to the transition from the snapshot's parent.
Omit declarations on snapshots with no claims. Save and index the new
snapshot.

## Read evidence

The following examples assume snapshots 1 and 2.

```bash
onedp graph context 2 --dataset demo
onedp graph explain 2 demo:image:1
onedp graph neighbors 2 demo:category:7
onedp graph changes 1 2 --dataset demo
onedp graph impact 1 2 demo:image:1
```

Each command emits JSON with `schema_version` and `extractor`. Read commands
require exact snapshot IDs and an existing index for each snapshot. They open
the history and graph read-only. Lists default to 20 items and accept
`--limit 1` through `--limit 100`. Each list reports `truncated` when more
matches exist. `context` returns IDs, coverage counts, and status codes.
`explain` adds paths and source digests for one entity.

Stable entity IDs are `DATASET:image:ID`, `DATASET:category:ID`, and
`DATASET:annotation:ID`. COCO numeric IDs are scoped to their dataset and
entity type. Keep the numeric IDs when revising rows. Annotation edges connect
observed annotations to their observed images and categories at the selected
snapshot. `impact` reports changes to an entity and its one-hop neighbors or
relationships observed in either snapshot.

The graph reports unknown presence if the relevant COCO table is missing or
partial. A table is partial if it contains an invalid row or duplicate ID.
Missing endpoints are counted separately. An observed relationship can
disappear from a result when the target evidence is partial. Check the coverage
before concluding that the relationship was removed.

`changes` compares row digests and saved image evidence. A changed image can
have different encoded bytes with identical decoded pixels. Pixel comparisons
use exact RGBA sample values, dimensions, and row-wise mirroring. They cover
PNG, JPEG, and PNM within the extractor limits. A color update declaration
with changed samples and equal dimensions is consistent with a color update.
The exact operation and cause remain unknown. Even an exact flip match
leaves the cause unknown.

## Rebuild the graph

The snapshot catalog and its saved payloads supply the evidence.
The graph uses a disposable `.onedp/graph.sqlite3`. It ties each projection to
its snapshot file manifest and extractor version. Indexing reuses COCO parse
and image decode results by file digest, extractor version, and artifact kind.
For histories with shared manifests, the first index walks the saved paths
once. A later index compares manifest roots and updates one disk-backed path
index. Identical roots reuse the whole graph. Discovery, interoperability
and each COCO dataset can reuse separate components. A changed annotations
file rebuilds its dataset, including its image dependency index. A changed
image revisits the datasets that reference its path. Historical reads look
up image versions in the selected snapshot. A transaction publishes the
new components and snapshot pin together.

The index report includes `manifest_changes` (all visited file entries on a
cold build, changed entries on an incremental build) and `image_paths_checked`
(distinct paths checked per dataset). Reusing an indexed root reports zero
for both. Changed source groups may still require a fresh discovery scan or
interoperability projection within their extractor limits.

Run `onedp graph index SNAPSHOT --rebuild` to refresh extraction directly from
saved bytes. To reset the entire graph, move its database out of `.onedp`
while commands are stopped. Index the snapshots you need again.

The COCO extractor processes up to 32 MiB per instances file and 64 MiB of
instances files per snapshot across datasets. It decodes image inputs up to
32 MiB and 4096 pixels per side. It reports unavailable evidence when files
exceed those limits or the decoder cannot read them. A dataset query loads the selected dataset and resolves its image paths.
An unscoped query can load every projected dataset in the snapshot. The CLI
limits returned JSON lists independently of this work.

## Install the Codex skill

Install `onedp` using the instructions in the [repository README](../README.md).
From the source checkout, copy the packaged skill into your Codex skills directory.

```bash
skill_dir="${CODEX_HOME:-$HOME/.codex}/skills/onedp-graph"
mkdir -p "$skill_dir"
cp skills/onedp-graph/SKILL.md "$skill_dir/SKILL.md"
```

Start a new Codex session in your pipeline and invoke `$onedp-graph`.
