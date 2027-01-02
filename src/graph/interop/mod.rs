mod dbt;
mod openlineage;

use super::{coco, query::page, valid_evidence_path, Indexer};
use crate::{pipeline::Files, Result};
use openlineage::{Event, EventType, Name};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Write,
};
use time::{format_description::well_known::Rfc3339, OffsetDateTime};

pub(super) const MAX_FILES: usize = 16;
const MAX_FILE: u64 = 8 << 20;
const MAX_TOTAL: u64 = 32 << 20;
const MAX_RECORDS: usize = 512;
const MAX_LABEL: usize = 512;

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Artifact {
    DbtManifest,
    OpenLineageJson,
    OpenLineageJsonl,
}

pub(super) fn artifact(path: &str) -> Option<Artifact> {
    let name = path.rsplit('/').next()?;
    if name == "manifest.json" {
        return Some(Artifact::DbtManifest);
    }
    let (stem, suffix) = name.rsplit_once('.')?;
    if stem != "openlineage" && !stem.starts_with("openlineage-") {
        return None;
    }
    match suffix {
        "json" => Some(Artifact::OpenLineageJson),
        "jsonl" | "ndjson" => Some(Artifact::OpenLineageJsonl),
        _ => None,
    }
}

fn label(value: &str) -> bool {
    !value.is_empty() && value.len() <= MAX_LABEL && !value.chars().any(char::is_control)
}

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Interop {
    sources: BTreeMap<String, Source>,
    nodes: BTreeMap<String, Node>,
    edges: BTreeSet<Edge>,
    scan_truncated: bool,
}

#[derive(Serialize, Deserialize)]
struct Source {
    digest: String,
    format: Artifact,
    accepted: usize,
    invalid: usize,
    unsupported: usize,
    unresolved: usize,
    stripped: usize,
    duplicates: usize,
    limited: bool,
    limited_records: usize,
}

impl Source {
    fn has_gaps(&self) -> bool {
        self.status() != "available" || self.stripped > 0
    }

    fn status(&self) -> &'static str {
        match (
            self.accepted,
            self.limited,
            self.invalid,
            self.unsupported,
            self.unresolved,
        ) {
            (0, true, _, _, _) => "limit_exceeded",
            (0, false, 0, 1.., _) => "unsupported",
            (0, false, 1.., _, _) => "invalid",
            (_, false, 0, 0, 0) => "available",
            _ => "partial",
        }
    }
}

#[derive(PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Node {
    DbtResource {
        path: String,
        project: Option<String>,
        unique_id: String,
        resource_type: Option<String>,
        dependencies_known: bool,
    },
    Job {
        name: Name,
    },
    Dataset {
        name: Name,
    },
    Run {
        run_id: String,
        job: String,
    },
    Event {
        event: Box<Event>,
        sources: BTreeSet<String>,
    },
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Relation {
    DeclaredDependency,
    ReportedRun,
    ReportedJob,
    ReportedInput,
    ReportedOutput,
}

#[derive(PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
struct Edge {
    from: String,
    to: String,
    relation: Relation,
}

fn id(prefix: &str, key: impl Serialize) -> Result<String> {
    Ok(format!(
        "{prefix}:{}",
        coco::digest(&serde_json::to_vec(&key)?)
    ))
}

fn has_entity_prefix(prefix: &str) -> bool {
    matches!(
        prefix,
        "dbt:resource" | "ol:job" | "ol:dataset" | "ol:run" | "ol:event"
    )
}

pub(super) fn recognizes(id: &str) -> bool {
    id.rsplit_once(':')
        .is_some_and(|(prefix, _)| has_entity_prefix(prefix))
}

fn validate_id(id: &str) -> Result<()> {
    let (prefix, digest) = id.rsplit_once(':').ok_or("invalid interoperability ID")?;
    if !has_entity_prefix(prefix)
        || digest.len() != 64
        || !digest
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err("invalid interoperability ID; use an ID from onedp graph interop".into());
    }
    Ok(())
}

impl Interop {
    pub fn build(indexer: &mut Indexer<'_>, files: &Files) -> Result<Self> {
        let mut graph = Self::default();
        let mut remaining = MAX_TOTAL;
        for (path, version) in files {
            let Some(format) = artifact(path) else {
                continue;
            };
            if !valid_evidence_path(path) {
                graph.scan_truncated = true;
                continue;
            }
            if graph.sources.len() == MAX_FILES {
                graph.scan_truncated = true;
                break;
            }
            let mut source = Source {
                format,
                digest: version.digest.clone(),
                accepted: 0,
                invalid: 0,
                unsupported: 0,
                unresolved: 0,
                duplicates: 0,
                stripped: 0,
                limited: false,
                limited_records: 0,
            };
            if version.size > MAX_FILE || version.size > remaining {
                source.limited = true;
            } else {
                remaining -= version.size;
                match format {
                    Artifact::DbtManifest => {
                        let parsed = indexer.extract(
                            "dbt/1",
                            "manifest_v12",
                            version,
                            |pipeline, version| Ok(dbt::parse(&pipeline.evidence_bytes(version)?)),
                        )?;
                        graph.manifest(path, &mut source, parsed)?;
                    }
                    Artifact::OpenLineageJson | Artifact::OpenLineageJsonl => {
                        let (kind, lines) = match format {
                            Artifact::OpenLineageJson => ("events_json", false),
                            _ => ("events_jsonl", true),
                        };
                        let batch = indexer.extract(
                            "openlineage/1",
                            kind,
                            version,
                            |pipeline, version| {
                                Ok(openlineage::parse(
                                    &pipeline.evidence_bytes(version)?,
                                    lines,
                                ))
                            },
                        )?;
                        source.accepted = batch.events.len();
                        source.invalid = batch.invalid;
                        source.unsupported = batch.unsupported;
                        source.limited = batch.limited;
                        source.limited_records = batch.limited_records;
                        source.stripped = batch.stripped;
                        for event in batch.events {
                            source.duplicates += usize::from(graph.event(path, event)?);
                        }
                    }
                }
            }
            graph.sources.insert(path.clone(), source);
        }
        Ok(graph)
    }

    fn manifest(&mut self, path: &str, source: &mut Source, manifest: dbt::Manifest) -> Result<()> {
        source.accepted = manifest.resources.len();
        source.invalid = manifest.invalid;
        source.unsupported = usize::from(manifest.unsupported);
        source.limited = manifest.limited;
        let resource_id = |key: &str| id("dbt:resource", (path, &manifest.project, key));
        let resource = |key: &str, resource_type, dependencies_known| Node::DbtResource {
            path: path.to_owned(),
            project: manifest.project.clone(),
            unique_id: key.to_owned(),
            resource_type,
            dependencies_known,
        };
        for (key, row) in &manifest.resources {
            let from = resource_id(key)?;
            self.nodes.insert(
                from.clone(),
                resource(key, Some(row.resource_type.clone()), row.dependencies_known),
            );
            source.unresolved += usize::from(!row.dependencies_known);
            for dependency in &row.depends_on {
                let to = resource_id(dependency)?;
                if !manifest.resources.contains_key(dependency) {
                    source.unresolved += 1;
                    self.nodes
                        .entry(to.clone())
                        .or_insert_with(|| resource(dependency, None, false));
                }
                self.edge(&from, &to, Relation::DeclaredDependency);
            }
        }
        Ok(())
    }

    fn event(&mut self, path: &str, event: Event) -> Result<bool> {
        let event_id = id("ol:event", &event)?;
        if let Some(Node::Event { sources, .. }) = self.nodes.get_mut(&event_id) {
            sources.insert(path.to_owned());
            return Ok(true);
        }
        let job = id("ol:job", &event.job)?;
        self.nodes.entry(job.clone()).or_insert_with(|| Node::Job {
            name: event.job.clone(),
        });
        let run = id("ol:run", (&job, &event.run.run_id))?;
        self.nodes.entry(run.clone()).or_insert_with(|| Node::Run {
            run_id: event.run.run_id.clone(),
            job: job.clone(),
        });
        self.edge(&event_id, &run, Relation::ReportedRun);
        self.edge(&run, &job, Relation::ReportedJob);
        for (names, relation) in [
            (&event.inputs, Relation::ReportedInput),
            (&event.outputs, Relation::ReportedOutput),
        ] {
            for name in names.iter().flatten() {
                let dataset = id("ol:dataset", name)?;
                self.nodes
                    .entry(dataset.clone())
                    .or_insert_with(|| Node::Dataset { name: name.clone() });
                self.edge(&event_id, &dataset, relation);
            }
        }
        self.nodes.insert(
            event_id,
            Node::Event {
                event: Box::new(event),
                sources: BTreeSet::from([path.to_owned()]),
            },
        );
        Ok(false)
    }

    fn edge(&mut self, from: &str, to: &str, relation: Relation) {
        self.edges.insert(Edge {
            from: from.to_owned(),
            to: to.to_owned(),
            relation,
        });
    }

    pub(super) fn scoped_dbt_resource(
        &self,
        pipeline: &crate::pipeline::Pipeline,
        snapshot: i64,
        manifest: &str,
        resource: &str,
    ) -> Result<Option<&str>> {
        let Some(id) = self.dbt_resource(manifest, resource) else {
            return Ok(None);
        };
        let Some(package) = resource.split('.').nth(1).filter(|name| !name.is_empty()) else {
            return Ok(None);
        };
        let Some(version) = pipeline
            .saved_version(snapshot, manifest)?
            .filter(|v| v.size <= MAX_FILE)
        else {
            return Ok(None);
        };
        let manifest = serde_json::from_slice::<Value>(&pipeline.evidence_bytes(&version)?).ok();
        let matches_project = manifest
            .as_ref()
            .and_then(|value| value["metadata"]["project_name"].as_str())
            == Some(package);
        Ok(matches_project.then_some(id))
    }

    pub(super) fn dbt_resource(&self, manifest: &str, resource: &str) -> Option<&str> {
        self.nodes.iter().find_map(|(id, node)| match node {
            Node::DbtResource {
                path,
                unique_id,
                resource_type: Some(_),
                ..
            } if path == manifest && unique_id == resource => Some(id.as_str()),
            _ => None,
        })
    }

    pub fn summary(&self) -> Value {
        json!({
            "sources": self.sources.len(), "entities": self.nodes.len(), "edges": self.edges.len(),
            "reported_events": self.nodes.values().filter(|node| matches!(node, Node::Event { .. })).count(),
            "sources_with_gaps": self.sources.values().filter(|source| source.has_gaps()).count(),
            "scan_truncated": self.scan_truncated,
        })
    }

    pub fn list(&self, limit: u32) -> Value {
        json!({
            "summary": self.summary(),
            "sources": page(self.sources.iter().map(|(path, source)| json!({
                "path": path, "status": source.status(), "evidence": source
            })), limit),
            "entities": page(self.nodes.iter().map(|(id, node)| node.brief(id)), limit),
        })
    }

    fn neighbors<'a>(&'a self, id: &'a str) -> impl Iterator<Item = &'a Edge> {
        self.edges
            .iter()
            .filter(move |edge| edge.from == id || edge.to == id)
    }

    pub fn explain(&self, id: &str, limit: u32, evidence: bool) -> Result<Value> {
        validate_id(id)?;
        let node = self.nodes.get(id);
        let mut result = json!({
            "entity": id, "record": node.map(|node| node.brief(id)),
            "neighbors": page(self.neighbors(id), limit), "coverage": self.summary(),
        });
        if evidence {
            let sources: Vec<_> = match node {
                Some(Node::DbtResource { path, .. }) => vec![path],
                Some(Node::Event { sources, .. }) => sources.iter().collect(),
                _ => Vec::new(),
            };
            result["sources"] = json!(page(sources.into_iter().map(|path| json!({
                "path": path, "status": self.sources[path].status(), "evidence": self.sources[path],
            })), limit));
            match node {
                Some(Node::Run { .. }) => {
                    let states =
                        self.neighbors(id)
                            .filter_map(|edge| match self.nodes.get(&edge.from) {
                                Some(Node::Event { event, .. }) => event.event_type,
                                _ => None,
                            });
                    let (starts, terminals) = states.fold((0, 0), |(starts, terminals), state| {
                        (
                            starts + usize::from(state == EventType::Start),
                            terminals + usize::from(state.terminal()),
                        )
                    });
                    result["reported_lifecycle"] =
                        json!({"start_events": starts, "terminal_events": terminals});
                }
                Some(Node::Event { event, .. }) => {
                    result["reported_event"] = json!(event);
                }
                _ => {}
            }
        }
        Ok(result)
    }

    pub fn changes(&self, after: &Self, limit: u32) -> Value {
        json!({
            "from_coverage": self.summary(), "to_coverage": after.summary(),
            "added_edges": page(after.edges.difference(&self.edges), limit),
            "removed_observations": page(self.edges.difference(&after.edges), limit),
            "added_entities": page(after.nodes.iter().filter(|(id, _)| !self.nodes.contains_key(*id))
                .map(|(id, node)| node.brief(id)), limit),
            "removed_entity_observations": page(self.nodes.iter().filter(|(id, _)| !after.nodes.contains_key(*id))
                .map(|(id, node)| node.brief(id)), limit),
            "changed_entities": page(self.nodes.iter().filter_map(|(id, before)| {
                let after = after.nodes.get(id)?;
                (before != after).then(|| json!({"id": id, "from": before.comparison_record(id), "to": after.comparison_record(id)}))
            }), limit),
        })
    }

    pub fn impact(&self, after: &Self, id: &str, limit: u32) -> Result<Value> {
        validate_id(id)?;
        Ok(json!({
            "entity": id,
            "from_record": self.nodes.get(id).map(|node| node.comparison_record(id)),
            "to_record": after.nodes.get(id).map(|node| node.comparison_record(id)),
            "from_coverage": self.summary(), "to_coverage": after.summary(),
            "added_edges": page(after.neighbors(id).filter(|edge| !self.edges.contains(edge)), limit),
            "removed_observations": page(self.neighbors(id).filter(|edge| !after.edges.contains(edge)), limit),
        }))
    }

    pub fn export_has_gaps(&self) -> bool {
        self.scan_truncated
            || self
                .sources
                .values()
                .any(|source| !matches!(source.format, Artifact::DbtManifest) && source.has_gaps())
    }

    pub fn export(
        &self,
        offset: usize,
        limit: u32,
        mut output: impl Write,
    ) -> Result<(usize, usize)> {
        let mut events: Vec<_> = self
            .nodes
            .iter()
            .filter_map(|(id, node)| match node {
                Node::Event { event, .. } => Some((
                    OffsetDateTime::parse(&event.event_time, &Rfc3339),
                    id,
                    event,
                )),
                _ => None,
            })
            .map(|(time, id, event)| Ok((time?, id, event)))
            .collect::<Result<_>>()?;
        events.sort_unstable_by(|a, b| (a.0, a.1).cmp(&(b.0, b.1)));
        let end = offset.saturating_add(limit as usize);
        let remaining = events.len().saturating_sub(end);
        let emitted = events.len().saturating_sub(offset).min(limit as usize);
        for (_, _, event) in events.into_iter().skip(offset).take(limit as usize) {
            serde_json::to_writer(&mut output, event)?;
            writeln!(output)?;
        }
        Ok((emitted, remaining))
    }
}

impl Node {
    fn comparison_record(&self, id: &str) -> Value {
        let mut record = self.brief(id);
        if let Self::Event { sources, .. } = self {
            // Sorted paths contain no NUL bytes, so each path has an unambiguous terminator.
            let paths: Vec<_> = sources
                .iter()
                .flat_map(|path| path.bytes().chain(std::iter::once(0)))
                .collect();
            record["provenance"] = json!({
                "source_count": sources.len(), "source_set_digest": coco::digest(&paths),
            });
        }
        record
    }

    fn brief(&self, id: &str) -> Value {
        match self {
            Self::DbtResource { .. } => json!({"id": id, "evidence": "declared", "record": self}),
            Self::Event { event, .. } => json!({
                "id": id, "kind": "event", "evidence": "externally_reported",
                "event_type": event.event_type, "event_time": event.event_time,
                "inputs_reported": event.inputs.is_some(), "outputs_reported": event.outputs.is_some(),
            }),
            _ => json!({"id": id, "evidence": "externally_reported", "record": self}),
        }
    }
}
