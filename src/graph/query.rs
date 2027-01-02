use super::{
    interop, load, open, valid_dataset, Command, Coverage, Dataset, Graph, Image, Scope,
    Transformation, EXTRACTOR,
};
use crate::{pipeline::Pipeline, Result};
use rusqlite::OpenFlags;
use serde::Serialize;
use serde_json::{json, Value};
use std::{collections::BTreeSet, fmt, str::FromStr};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Kind {
    Image,
    Category,
    Annotation,
}

impl fmt::Display for Kind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Image => "image",
            Self::Category => "category",
            Self::Annotation => "annotation",
        })
    }
}

type Key = (Kind, i64);

struct Entity<'a> {
    dataset: &'a str,
    key: Key,
}

impl<'a> Entity<'a> {
    fn parse(text: &'a str) -> Result<Self> {
        let bad_id =
            "expected entity ID DATASET:image:ID, DATASET:category:ID, or DATASET:annotation:ID";
        let mut parts = text.splitn(3, ':');
        let dataset = parts.next().filter(|id| valid_dataset(id)).ok_or(bad_id)?;
        let kind = match parts.next() {
            Some("image") => Kind::Image,
            Some("category") => Kind::Category,
            Some("annotation") => Kind::Annotation,
            _ => return Err(bad_id.into()),
        };
        let id = parts
            .next()
            .and_then(|id| i64::from_str(id).ok())
            .ok_or(bad_id)?;
        Ok(Self {
            dataset,
            key: (kind, id),
        })
    }

    fn id(&self) -> String {
        qualified(self.dataset, self.key)
    }
}

fn qualified(dataset: &str, (kind, id): Key) -> String {
    format!("{dataset}:{kind}:{id}")
}

impl Dataset {
    fn summary(&self) -> Value {
        json!({
            "annotation_source_status": self.annotations.status,
            "images": {"count": self.images.len(), "coverage": self.image_coverage},
            "categories": {"count": self.categories.len(), "coverage": self.category_coverage},
            "annotations": {"count": self.instances.len(), "coverage": self.annotation_coverage},
            "missing_image_files": self.images.values().filter(|image| image.file.digest.is_none()).count(),
            "unavailable_pixels": self.images.values().filter(|image| image.pixels.is_none()).count(),
            "unresolved_annotations": self.unresolved_annotations,
            "unresolved_transformations": self.unresolved_transformations,
        })
    }

    fn keys(&self) -> impl Iterator<Item = Key> + '_ {
        self.images
            .keys()
            .map(|id| (Kind::Image, *id))
            .chain(self.categories.keys().map(|id| (Kind::Category, *id)))
            .chain(self.instances.keys().map(|id| (Kind::Annotation, *id)))
    }

    fn row_digest(&self, (kind, id): Key) -> Option<&str> {
        match kind {
            Kind::Image => self.images.get(&id).map(|image| image.digest.as_str()),
            Kind::Category => self.categories.get(&id).map(String::as_str),
            Kind::Annotation => self
                .instances
                .get(&id)
                .map(|annotation| annotation.digest.as_str()),
        }
    }

    fn coverage(&self, kind: Kind) -> Coverage {
        match kind {
            Kind::Image => self.image_coverage,
            Kind::Category => self.category_coverage,
            Kind::Annotation => self.annotation_coverage,
        }
    }

    fn related(&self, (kind, id): Key) -> Box<dyn Iterator<Item = Key> + '_> {
        if self.row_digest((kind, id)).is_none() {
            return Box::new(std::iter::empty());
        }
        match kind {
            Kind::Annotation => {
                let annotation = &self.instances[&id];
                Box::new(
                    [
                        (Kind::Image, annotation.image),
                        (Kind::Category, annotation.category),
                    ]
                    .into_iter()
                    .filter(|key| self.row_digest(*key).is_some()),
                )
            }
            Kind::Image => Box::new(
                self.instances
                    .iter()
                    .filter(move |(_, annotation)| annotation.image == id)
                    .map(|(id, _)| (Kind::Annotation, *id)),
            ),
            Kind::Category => Box::new(
                self.instances
                    .iter()
                    .filter(move |(_, annotation)| annotation.category == id)
                    .map(|(id, _)| (Kind::Annotation, *id)),
            ),
        }
    }
}

#[derive(Serialize)]
pub(super) struct Page<T> {
    items: Vec<T>,
    truncated: bool,
}

pub(super) fn page<T>(items: impl IntoIterator<Item = T>, limit: u32) -> Page<T> {
    let limit = limit as usize;
    let mut items: Vec<T> = items.into_iter().take(limit + 1).collect();
    let truncated = items.len() > limit;
    items.truncate(limit);
    Page { items, truncated }
}

pub(super) fn execute(pipeline: &Pipeline, command: Command) -> Result<Value> {
    if let Command::Context { snapshot, .. } = &command {
        if !pipeline.graph_path().try_exists()? {
            return Err(format!("graph is missing; run onedp graph index {snapshot}").into());
        }
    }
    let db = open(pipeline, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    // Keep both graph projections on one SQLite read snapshot during a comparison.
    let tx = db.unchecked_transaction()?;
    let mut result = match command {
        Command::Trace(_)
        | Command::Profile { .. }
        | Command::Index { .. }
        | Command::Discover { .. }
        | Command::ExportOpenlineage { .. } => {
            unreachable!()
        }
        Command::Datasets {
            snapshot,
            id,
            from,
            after,
            limit,
        } => super::datasets::query(
            pipeline,
            &tx,
            snapshot,
            id.as_deref(),
            from,
            after.as_deref(),
            limit,
        )?,
        Command::Interop { snapshot, limit } => {
            let graph = load(pipeline, &tx, snapshot, Scope::Interop)?;
            let mut response = graph.interop(snapshot)?.list(limit);
            response["snapshot"] = json!(snapshot);
            response
        }
        Command::Explain {
            snapshot,
            ref entity,
            limit,
        }
        | Command::Neighbors {
            snapshot,
            ref entity,
            limit,
        } if interop::recognizes(entity) => {
            let graph = load(pipeline, &tx, snapshot, Scope::Interop)?;
            let mut response = graph.interop(snapshot)?.explain(
                entity,
                limit,
                matches!(command, Command::Explain { .. }),
            )?;
            response["snapshot"] = json!(snapshot);
            response
        }
        Command::Context {
            snapshot,
            dataset,
            limit,
        } => {
            let selection = select(dataset.as_deref())?;
            let graph = load(
                pipeline,
                &tx,
                snapshot,
                selection.map_or(Scope::All, Scope::Dataset),
            )?;
            let selected = graph
                .datasets
                .iter()
                .filter(|(id, _)| selection.is_none_or(|name| name == *id));
            let datasets = page(
                selected.clone().map(|(id, dataset)| {
                    json!({
                        "id": id, "coverage": dataset.summary(),
                    })
                }),
                limit,
            );
            let entities = page(
                selected
                    .flat_map(|(id, dataset)| dataset.keys().map(move |key| qualified(id, key))),
                limit,
            );
            let (coco, schemas) = graph.discovery.counts();
            let interoperability = selection
                .is_none()
                .then(|| {
                    graph
                        .interoperability
                        .as_ref()
                        .map(interop::Interop::summary)
                })
                .flatten();
            json!({
                "snapshot": snapshot, "config_status": graph.config.status,
                "dataset": selection, "datasets": datasets, "entities": entities,
                "interoperability": interoperability,
                "coverage": {
                    "legacy_dataset_scope": "coco", "coco_config": graph.config.status,
                    "schema_candidates": schemas, "scan_truncated": graph.discovery.truncated,
                    "next_queries": ["graph discover", "graph interop", "graph profile", "graph trace"],
                },
                "discovery": {"coco_candidates": coco, "other_candidates": schemas, "scan_truncated": graph.discovery.truncated},
            })
        }
        Command::Explain {
            snapshot,
            entity,
            limit,
        } => {
            let entity = Entity::parse(&entity)?;
            let graph = load(pipeline, &tx, snapshot, Scope::Dataset(entity.dataset))?;
            let mut result = single(&graph, snapshot, &entity, limit);
            let dataset = graph.datasets.get(entity.dataset);
            let image = dataset.and_then(|dataset| image(dataset, entity.key));
            result["evidence"] = json!({
                "config": graph.config,
                "instances": dataset.map(|data| &data.annotations),
                "row_digest": dataset.and_then(|data| data.row_digest(entity.key)),
                "image_file": image.map(|image| &image.file),
                "pixel_dimensions": image.and_then(|image| image.pixels.as_ref().map(|pixels| [pixels.width, pixels.height])),
                "declared_transformation": image.and_then(|image| image.declared),
            });
            result
        }
        Command::Neighbors {
            snapshot,
            entity,
            limit,
        } => {
            let entity = Entity::parse(&entity)?;
            let graph = load(pipeline, &tx, snapshot, Scope::Dataset(entity.dataset))?;
            single(&graph, snapshot, &entity, limit)
        }
        Command::Changes {
            from,
            to,
            dataset,
            limit,
        } => {
            let selection = select(dataset.as_deref())?;
            let scope = selection.map_or(Scope::All, Scope::Dataset);
            let old = load(pipeline, &tx, from, scope)?;
            let new = load(pipeline, &tx, to, scope)?;
            let declaration_applies = pipeline.snapshot_parent(to)? == Some(from);
            let names: BTreeSet<_> = old
                .datasets
                .keys()
                .chain(new.datasets.keys())
                .filter(|id| dataset.as_ref().is_none_or(|name| name == *id))
                .collect();
            let changes = names.iter().flat_map(|id| {
                let before = old.datasets.get(*id);
                let after = new.datasets.get(*id);
                let keys: BTreeSet<_> = before
                    .into_iter()
                    .flat_map(Dataset::keys)
                    .chain(after.into_iter().flat_map(Dataset::keys))
                    .collect();
                keys.into_iter()
                    .filter_map(move |key| change(id, key, before, after, declaration_applies))
            });
            let coverage = page(
                names.iter().map(|id| {
                    json!({
                        "id": id,
                        "from": old.datasets.get(*id).map(Dataset::summary),
                        "to": new.datasets.get(*id).map(Dataset::summary),
                    })
                }),
                limit,
            );
            let interoperability = if selection.is_none() {
                old.interoperability
                    .as_ref()
                    .zip(new.interoperability.as_ref())
                    .map(|(before, after)| before.changes(after, limit))
            } else {
                None
            };
            json!({
                "from": from, "to": to, "dataset": selection,
                "interoperability": interoperability,
                "from_config_status": old.config.status, "to_config_status": new.config.status,
                "coverage": coverage, "changes": page(changes, limit),
            })
        }
        Command::Impact {
            from,
            to,
            entity,
            limit,
        } if interop::recognizes(&entity) => {
            let old = load(pipeline, &tx, from, Scope::Interop)?;
            let new = load(pipeline, &tx, to, Scope::Interop)?;
            let mut response = old
                .interop(from)?
                .impact(new.interop(to)?, &entity, limit)?;
            response["from"] = json!(from);
            response["to"] = json!(to);
            response
        }
        Command::Impact {
            from,
            to,
            entity,
            limit,
        } => {
            let entity = Entity::parse(&entity)?;
            let old = load(pipeline, &tx, from, Scope::Dataset(entity.dataset))?;
            let new = load(pipeline, &tx, to, Scope::Dataset(entity.dataset))?;
            let declaration_applies = pipeline.snapshot_parent(to)? == Some(from);
            let before = old.datasets.get(entity.dataset);
            let after = new.datasets.get(entity.dataset);
            let old_edges: BTreeSet<_> = before
                .into_iter()
                .flat_map(|data| data.related(entity.key))
                .collect();
            let new_edges: BTreeSet<_> = after
                .into_iter()
                .flat_map(|data| data.related(entity.key))
                .collect();
            let neighbors = old_edges.union(&new_edges).filter_map(|key| {
                let before_edge = old_edges.contains(key);
                let after_edge = new_edges.contains(key);
                let change = change(entity.dataset, *key, before, after, declaration_applies);
                (before_edge != after_edge || change.is_some()).then(|| {
                    json!({
                        "id": qualified(entity.dataset, *key),
                        "edge_observed_from": before_edge, "edge_observed_to": after_edge,
                        "change": change,
                    })
                })
            });
            json!({
                "from": from, "to": to, "entity": entity.id(),
                "from_config_status": old.config.status, "to_config_status": new.config.status,
                "from_coverage": before.map(Dataset::summary), "to_coverage": after.map(Dataset::summary),
                "from_presence": presence(before, entity.key), "to_presence": presence(after, entity.key),
                "change": change(entity.dataset, entity.key, before, after, declaration_applies),
                "affected_neighbors": page(neighbors, limit),
            })
        }
    };
    result["schema_version"] = json!(1);
    result["extractor"] = json!(EXTRACTOR);
    Ok(result)
}

fn select(dataset: Option<&str>) -> Result<Option<&str>> {
    if dataset.is_some_and(|id| !valid_dataset(id)) {
        return Err("invalid dataset ID".into());
    }
    Ok(dataset)
}

fn single(graph: &Graph, snapshot: i64, entity: &Entity<'_>, limit: u32) -> Value {
    let dataset = graph.datasets.get(entity.dataset);
    let neighbors = dataset.into_iter().flat_map(|data| data.related(entity.key)).map(|key| json!({
        "id": qualified(entity.dataset, key),
        "relation": match entity.key.0 {
            Kind::Annotation => if key.0 == Kind::Image { "annotates" } else { "classified_as" },
            Kind::Image => "annotated_by",
            Kind::Category => "classifies",
        },
    }));
    json!({
        "snapshot": snapshot, "entity": entity.id(), "config_status": graph.config.status,
        "presence": presence(dataset, entity.key), "coverage": dataset.map(Dataset::summary),
        "neighbors": page(neighbors, limit),
    })
}

fn presence(dataset: Option<&Dataset>, key: Key) -> &'static str {
    if dataset.is_some_and(|data| data.row_digest(key).is_some()) {
        "observed"
    } else if dataset.is_some_and(|data| data.coverage(key.0) == Coverage::Complete) {
        "absent"
    } else {
        "unknown"
    }
}

fn image(dataset: &Dataset, (kind, id): Key) -> Option<&Image> {
    if kind == Kind::Image {
        dataset.images.get(&id)
    } else {
        None
    }
}

fn change(
    name: &str,
    key: Key,
    before: Option<&Dataset>,
    after: Option<&Dataset>,
    declaration_applies: bool,
) -> Option<Value> {
    let old_row = before.and_then(|data| data.row_digest(key));
    let new_row = after.and_then(|data| data.row_digest(key));
    let id = qualified(name, key);
    let from_presence = presence(before, key);
    let to_presence = presence(after, key);
    let (old_row, new_row) = match (old_row, new_row) {
        (Some(old), Some(new)) => (old, new),
        (None, None) => return None,
        _ => {
            let status = match (from_presence, to_presence) {
                ("absent", "observed") => "added",
                ("observed", "absent") => "removed",
                _ => "unknown",
            };
            return Some(
                json!({"id": id, "status": status, "from_presence": from_presence, "to_presence": to_presence}),
            );
        }
    };
    let row_changed = old_row != new_row;
    let status = "modified";
    if key.0 == Kind::Annotation {
        let old_edges: Vec<_> = before
            .into_iter()
            .flat_map(|data| data.related(key))
            .collect();
        let new_edges: Vec<_> = after
            .into_iter()
            .flat_map(|data| data.related(key))
            .collect();
        let observed_edges_changed = old_edges != new_edges;
        return (row_changed || observed_edges_changed).then(|| {
            json!({
                "id": id, "status": status, "row_changed": row_changed,
                "observed_edges_changed": observed_edges_changed,
            })
        });
    }
    let (Some(old), Some(new)) = (
        before.and_then(|data| image(data, key)),
        after.and_then(|data| image(data, key)),
    ) else {
        return row_changed.then(|| json!({"id": id, "status": status, "row_changed": true}));
    };
    let bytes_changed = old
        .file
        .digest
        .as_ref()
        .zip(new.file.digest.as_ref())
        .map(|(old, new)| old != new);
    let evidence_changed = old.file.digest != new.file.digest || old.path != new.path;
    if !row_changed && !evidence_changed && !(declaration_applies && new.declared.is_some()) {
        return None;
    }
    let observed = old.pixels.as_ref().zip(new.pixels.as_ref());
    let same_dimensions =
        observed.map(|(old, new)| (old.width, old.height) == (new.width, new.height));
    let pixel_change = match (observed, same_dimensions) {
        (Some((old, new)), Some(true)) if old.digest == new.digest => "unchanged",
        (Some(_), Some(true)) => "changed",
        (Some(_), Some(false)) => "dimensions_changed",
        _ => "unknown",
    };
    let declared = new.declared.filter(|_| declaration_applies);
    let declaration_check = match (declared, observed, same_dimensions) {
        (Some(Transformation::HorizontalFlip), Some((old, new)), Some(true))
            if old.flipped_digest == new.digest =>
        {
            "matches_horizontal_flip"
        }
        (Some(Transformation::HorizontalFlip), Some(_), _) => "differs_from_horizontal_flip",
        (Some(Transformation::ColorUpdate), Some(_), Some(false)) => "dimensions_changed",
        (Some(Transformation::ColorUpdate), Some(_), _) if pixel_change == "unchanged" => {
            "pixels_unchanged"
        }
        (Some(Transformation::ColorUpdate), Some(_), _) => "consistent_with_color_update",
        (Some(_), None, _) => "pixel_evidence_unavailable",
        (None, _, _) => "undeclared",
    };
    let status = if row_changed || evidence_changed {
        status
    } else {
        "declared_only"
    };
    Some(json!({
        "id": id, "status": status, "row_changed": row_changed, "bytes_changed": bytes_changed,
        "from_image_status": old.file.status, "to_image_status": new.file.status,
        "pixel_change": pixel_change, "declared_transformation": declared,
        "declaration_check": declaration_check, "cause": "unknown",
    }))
}
