use super::{datasets, schema, unique_json, valid_evidence_path, Config, CONFIG};
use crate::{
    pipeline::{Pipeline, Version},
    Result,
};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};

const MAX_ARTIFACT: u64 = 8 << 20;
const MAX_TOTAL: u64 = 32 << 20;
const MAX_DATASETS: usize = 256;
const MAX_PARTITIONS: usize = 4096;

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Sources {
    schema_version: u32,
    #[serde(default)]
    files: Vec<File>,
    #[serde(default)]
    partitioned_files: Vec<LocalInventory>,
    #[serde(default)]
    metadata: Metadata,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Metadata {
    Paths(Vec<String>),
    Segments(Vec<Segment>),
}

impl Default for Metadata {
    fn default() -> Self {
        Self::Paths(Vec::new())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Segment {
    path: String,
    records: usize,
    bytes: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LocalInventory {
    namespace: String,
    name: String,
    locator: String,
    partitions: Vec<LocalPartition>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LocalPartition {
    id: String,
    path: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    namespace: String,
    name: String,
    path: String,
    key: Option<Key>,
    producer: Option<Producer>,
    #[serde(default)]
    metrics: Vec<FileMetric>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FileMetric {
    name: String,
    unit: String,
    definition: String,
    path: String,
    pointer: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Artifact {
    schema_version: u32,
    datasets: Vec<Observation>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Observation {
    namespace: String,
    name: String,
    source: Source,
    coverage: Coverage,
    partitions: Vec<Partition>,
    schema: Option<Schema>,
    key: Option<Key>,
    #[serde(default)]
    metrics: Vec<Metric>,
    producer: Option<Producer>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Source {
    kind: SourceKind,
    locator: String,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum SourceKind {
    File,
    Postgresql,
    Mongodb,
    ObjectStorage,
    Other,
}

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Coverage {
    Complete,
    Partial,
    Unknown,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Partition {
    id: String,
    token: String,
    strength: Strength,
}

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Strength {
    Exact,
    Opaque,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Schema {
    coverage: Coverage,
    fields: Vec<Field>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Field {
    name: String,
    #[serde(rename = "type")]
    kind: String,
    nullable: Option<bool>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Key {
    fields: Vec<String>,
    coverage: Coverage,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Metric {
    name: String,
    unit: String,
    definition: String,
    coverage: Coverage,
    value: Option<f64>,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Producer {
    Dbt { manifest: String, unique_id: String },
    Declared { id: String },
}

fn identifier(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn label(s: &str) -> bool {
    !s.trim().is_empty() && s.len() <= 512 && !s.chars().any(char::is_control)
}

fn distinct<'a>(values: impl IntoIterator<Item = &'a str>) -> bool {
    let mut seen = BTreeSet::new();
    values.into_iter().all(|s| label(s) && seen.insert(s))
}

fn valid_producer(producer: &Producer) -> bool {
    match producer {
        Producer::Dbt {
            manifest,
            unique_id,
        } => valid_evidence_path(manifest) && label(unique_id),
        Producer::Declared { id } => label(id),
    }
}

fn pointer(path: &str) -> bool {
    path.len() <= 512
        && path.starts_with('/')
        && !path.chars().any(char::is_control)
        && path
            .split('~')
            .skip(1)
            .all(|part| part.starts_with(['0', '1']))
}

impl Sources {
    fn valid(&self) -> bool {
        (match (&self.metadata, self.schema_version) {
            (Metadata::Paths(paths), 1) => {
                paths.len() <= 16
                    && distinct(paths.iter().map(String::as_str))
                    && paths.iter().all(|path| valid_evidence_path(path))
            }
            (Metadata::Segments(_), 2) => true,
            _ => false,
        }) && self.files.len() <= 100
            && self.partitioned_files.len() <= 100
            && self.partitioned_files.iter().all(|inventory| {
                identifier(&inventory.namespace)
                    && identifier(&inventory.name)
                    && valid_evidence_path(&inventory.locator)
                    && inventory.partitions.len() <= MAX_PARTITIONS
                    && distinct(inventory.partitions.iter().map(|part| part.id.as_str()))
                    && distinct(inventory.partitions.iter().map(|part| part.path.as_str()))
                    && inventory
                        .partitions
                        .iter()
                        .all(|part| valid_evidence_path(&part.path))
            })
            && self.files.iter().all(|file| {
                identifier(&file.namespace)
                    && identifier(&file.name)
                    && valid_evidence_path(&file.path)
                    && schema::Format::for_path(&file.path).is_some()
                    && file
                        .key
                        .as_ref()
                        .is_none_or(|key| key.valid() && key.coverage == Coverage::Unknown)
                    && file.producer.as_ref().is_none_or(valid_producer)
                    && file.metrics.len() <= 64
                    && distinct(file.metrics.iter().map(|metric| metric.name.as_str()))
                    && file.metrics.iter().all(|metric| {
                        label(&metric.unit)
                            && label(&metric.definition)
                            && valid_evidence_path(&metric.path)
                            && pointer(&metric.pointer)
                    })
            })
    }
}

impl Key {
    fn valid(&self) -> bool {
        (1..=64).contains(&self.fields.len()) && distinct(self.fields.iter().map(String::as_str))
    }
}

impl Observation {
    fn valid(&self) -> bool {
        identifier(&self.namespace)
            && identifier(&self.name)
            && label(&self.source.locator)
            && !self.source.locator.contains("://")
            && (!matches!(self.source.kind, SourceKind::File)
                || valid_evidence_path(&self.source.locator))
            && self.partitions.len() <= MAX_PARTITIONS
            && distinct(self.partitions.iter().map(|p| p.id.as_str()))
            && self.partitions.iter().all(|p| label(&p.token))
            && self.schema.as_ref().is_none_or(|schema| {
                schema.fields.len() <= 256
                    && distinct(schema.fields.iter().map(|field| field.name.as_str()))
                    && schema.fields.iter().all(|field| label(&field.kind))
            })
            && self.key.as_ref().is_none_or(|key| {
                key.valid()
                    && self.schema.as_ref().is_none_or(|schema| {
                        schema.coverage != Coverage::Complete
                            || key
                                .fields
                                .iter()
                                .all(|name| schema.fields.iter().any(|field| &field.name == name))
                    })
            })
            && self.metrics.len() <= 64
            && distinct(self.metrics.iter().map(|metric| metric.name.as_str()))
            && self.metrics.iter().all(|metric| {
                label(&metric.unit)
                    && label(&metric.definition)
                    && metric.value.is_none_or(f64::is_finite)
                    && (metric.coverage != Coverage::Complete || metric.value.is_some())
            })
            && self.producer.as_ref().is_none_or(valid_producer)
    }
}

fn id(namespace: &str, name: &str) -> String {
    format!("dataset:{namespace}:{name}")
}

fn artifact(
    pipeline: &Pipeline,
    snapshot: i64,
    path: &str,
    remaining: &mut u64,
) -> Result<(&'static str, Option<Artifact>)> {
    let Some(version) = pipeline.saved_version(snapshot, path)? else {
        return Ok(("missing", None));
    };
    if version.size > MAX_ARTIFACT || version.size > *remaining {
        return Ok(("limit_exceeded", None));
    }
    *remaining -= version.size;
    read_artifact(pipeline, snapshot, path, &version)
}

fn read_artifact(
    pipeline: &Pipeline,
    snapshot: i64,
    path: &str,
    version: &Version,
) -> Result<(&'static str, Option<Artifact>)> {
    let bytes = pipeline.evidence_bytes(version).map_err(|error| format!("dataset evidence incomplete: cannot read saved metadata {path} for snapshot {snapshot}: {error}"))?;
    let Some(json) = unique_json::parse(&bytes) else {
        return Ok(("invalid", None));
    };
    if json
        .get("schema_version")
        .and_then(serde_json::Value::as_u64)
        .is_some_and(|v| v != 1)
    {
        return Ok(("unsupported", None));
    }
    let Ok(parsed) = serde_json::from_value::<Artifact>(json) else {
        return Ok(("invalid", None));
    };
    if parsed.schema_version != 1
        || parsed.datasets.len() > MAX_DATASETS
        || !parsed.datasets.iter().all(Observation::valid)
    {
        return Ok(("invalid", None));
    }
    Ok(("available", Some(parsed)))
}

fn saved_metric(
    pipeline: &Pipeline,
    snapshot: i64,
    metric: &FileMetric,
) -> Result<serde_json::Value> {
    let version = pipeline.saved_version(snapshot, &metric.path)?;
    let (value, unknown_reason) = match version.as_ref() {
        None => (None, Some("missing")),
        Some(version) if version.size > 256 << 10 => (None, Some("byte_limit")),
        Some(version) => match unique_json::parse(&pipeline.evidence_bytes(version)?) {
            None => (None, Some("invalid_json")),
            Some(json) => match json
                .pointer(&metric.pointer)
                .and_then(serde_json::Value::as_f64)
            {
                Some(value) => (Some(value), None),
                None => (None, Some("missing_or_non_numeric")),
            },
        },
    };
    Ok(json!({
        "name": metric.name, "unit": metric.unit, "definition": metric.definition,
        "path": metric.path, "pointer": metric.pointer, "version": version,
        "value": value, "unknown_reason": unknown_reason,
        "coverage": if value.is_some() { "complete" } else { "unknown" },
    }))
}

fn put_observation(
    db: &Connection,
    snapshot: i64,
    id: &str,
    path: &str,
    mut observation: Observation,
) -> Result<()> {
    observation
        .partitions
        .sort_unstable_by(|a, b| a.id.cmp(&b.id));
    let exact = observation.coverage == Coverage::Complete
        && observation
            .partitions
            .iter()
            .all(|part| part.strength == Strength::Exact);
    datasets::put(
        db,
        snapshot,
        id,
        json!({
            "namespace": observation.namespace, "name": observation.name,
            "source": observation.source, "partitions": observation.partitions,
        }),
        exact,
        json!({
            "metadata_path": path, "coverage": observation.coverage, "version_exact": exact,
            "schema": observation.schema, "key": observation.key, "metrics": observation.metrics,
            "producer": observation.producer,
        }),
    )
}

// Both graph formats call this inside the transaction that replaces the snapshot pin.
fn stage_segments(
    pipeline: &Pipeline,
    db: &Connection,
    snapshot: i64,
    segments: &[Segment],
    local: &BTreeMap<String, usize>,
) -> Result<()> {
    if segments.len() > 40 {
        return Err(format!("{CONFIG}: at most 40 metadata segments are allowed").into());
    }
    if let Some((id, _)) = local.iter().find(|(_, count)| **count > 1) {
        return Err(format!("{CONFIG}: duplicate local dataset {id}").into());
    }
    let mut paths = BTreeSet::new();
    let mut total_bytes = 0;
    let mut records = local.len();
    let mut saved = Vec::with_capacity(segments.len());
    for segment in segments {
        let path = &segment.path;
        if !label(path) || !valid_evidence_path(path) || !paths.insert(path) {
            return Err(format!("{CONFIG}: invalid or repeated segment path {path:?}").into());
        }
        if !(1..=MAX_DATASETS).contains(&segment.records) || segment.bytes > MAX_ARTIFACT {
            return Err(format!("metadata segment {path}: segment limit exceeded").into());
        }
        records += segment.records;
        total_bytes += segment.bytes;
        if total_bytes > MAX_TOTAL || records > 10_240 {
            return Err(format!("metadata segment {path}: snapshot limit exceeded").into());
        }
        let version = pipeline
            .saved_version(snapshot, path)?
            .ok_or_else(|| format!("metadata segment {path}: missing"))?;
        if version.size != segment.bytes {
            return Err(format!("metadata segment {path}: byte length mismatch").into());
        }
        saved.push((segment, version));
    }

    let mut exists = db.prepare(
        "SELECT EXISTS(SELECT 1 FROM dataset_graph_v1_stamps WHERE snapshot=?1 AND id=?2)",
    )?;
    for (segment, version) in saved {
        let path = &segment.path;
        let (status, parsed) = read_artifact(pipeline, snapshot, path, &version)?;
        let parsed = parsed.ok_or_else(|| format!("metadata segment {path}: {status}"))?;
        if parsed.datasets.len() != segment.records {
            return Err(format!("metadata segment {path}: record count mismatch").into());
        }
        for observation in parsed.datasets {
            let id = id(&observation.namespace, &observation.name);
            if local.contains_key(&id)
                || exists.query_row(rusqlite::params![snapshot, id], |row| row.get::<_, bool>(0))?
            {
                return Err(format!("metadata segment {path}: duplicate dataset {id}").into());
            }
            put_observation(db, snapshot, &id, path, observation)?;
        }
        datasets::source_status(db, snapshot, path, "available")?;
    }
    Ok(())
}

pub(super) fn index(pipeline: &Pipeline, db: &Connection, snapshot: i64) -> Result<()> {
    let Some(version) = pipeline.saved_version(snapshot, CONFIG)? else {
        return Ok(());
    };
    if version.size > 64 << 10 {
        return Ok(());
    }
    let json = unique_json::parse(&pipeline.evidence_bytes(&version)?);
    let segmented = json
        .as_ref()
        .and_then(|root| root.pointer("/dataset_sources/schema_version"))
        .and_then(serde_json::Value::as_u64)
        == Some(2);
    let config = json.and_then(|json| serde_json::from_value::<Config>(json).ok());
    let Some(config) = config.filter(Config::valid) else {
        if segmented {
            return Err(format!("{CONFIG}: invalid version 2 segment declarations").into());
        }
        return Ok(());
    };
    let Some(section) = config.dataset_sources else {
        return Ok(());
    };
    if section["schema_version"]
        .as_u64()
        .is_some_and(|version| !matches!(version, 1 | 2))
    {
        return datasets::source_status(db, snapshot, CONFIG, "unsupported");
    }
    let sources = serde_json::from_value::<Sources>(section)
        .ok()
        .filter(Sources::valid);
    let Some(sources) = sources else {
        if segmented {
            return Err(format!("{CONFIG}: invalid version 2 segment declarations").into());
        }
        return datasets::source_status(db, snapshot, CONFIG, "invalid");
    };

    let mut remaining = MAX_TOTAL;
    let mut imported = BTreeMap::new();
    let mut counts = BTreeMap::new();
    for file in &sources.files {
        *counts.entry(id(&file.namespace, &file.name)).or_insert(0) += 1;
    }
    for inventory in &sources.partitioned_files {
        *counts
            .entry(id(&inventory.namespace, &inventory.name))
            .or_insert(0) += 1;
    }
    let paths = match &sources.metadata {
        Metadata::Segments(segments) => {
            stage_segments(pipeline, db, snapshot, segments, &counts)?;
            &[][..]
        }
        Metadata::Paths(paths) => paths.as_slice(),
    };
    for path in paths {
        let (status, artifact) = artifact(pipeline, snapshot, path, &mut remaining)?;
        datasets::source_status(db, snapshot, path, status)?;
        if let Some(artifact) = artifact {
            for observation in &artifact.datasets {
                *counts
                    .entry(id(&observation.namespace, &observation.name))
                    .or_insert(0) += 1;
            }
            imported.insert(path, artifact.datasets);
        }
    }
    for (path, observations) in imported {
        let mut ambiguous = false;
        for observation in observations {
            let id = id(&observation.namespace, &observation.name);
            if counts[&id] != 1 {
                ambiguous = true;
                continue;
            }
            put_observation(db, snapshot, &id, path, observation)?;
        }
        if ambiguous {
            datasets::source_status(db, snapshot, path, "ambiguous")?;
        }
    }
    for mut inventory in sources.partitioned_files {
        let id = id(&inventory.namespace, &inventory.name);
        if counts[&id] != 1 {
            datasets::source_status(db, snapshot, &id, "ambiguous")?;
            continue;
        }
        inventory
            .partitions
            .sort_unstable_by(|a, b| a.path.cmp(&b.path));
        let root = pipeline.manifest_root(snapshot)?;
        let mut lookup = root.as_deref().map(|root| pipeline.manifest_lookup(root));
        let mut parts = Vec::new();
        let mut missing = Vec::new();
        for part in inventory.partitions {
            let digest = match &mut lookup {
                Some(lookup) => lookup.get(&part.path)?.map(|v| v.digest.clone()),
                None => pipeline
                    .saved_version(snapshot, &part.path)?
                    .map(|v| v.digest),
            };
            if let Some(token) = digest {
                parts.push(Partition {
                    id: part.id,
                    token,
                    strength: Strength::Exact,
                });
            } else {
                missing.push(part.id);
            }
        }
        parts.sort_unstable_by(|a, b| a.id.cmp(&b.id));
        missing.sort_unstable();
        let exact = missing.is_empty();
        datasets::put(
            db,
            snapshot,
            &id,
            json!({"namespace": inventory.namespace, "name": inventory.name,
                "source":{"kind":"file","locator": inventory.locator}, "partitions":parts}),
            exact,
            json!({"coverage": if exact { "complete" } else { "partial" },
                "version_exact":exact, "declaration_path":CONFIG, "missing_partitions":missing}),
        )?;
    }
    let mut metric_budget = 32 << 20;
    for file in sources.files {
        let id = id(&file.namespace, &file.name);
        if counts[&id] != 1 {
            datasets::source_status(db, snapshot, &id, "ambiguous")?;
            continue;
        }
        let version = pipeline.saved_version(snapshot, &file.path)?;
        let schema = version
            .as_ref()
            .map(|version| {
                schema::probe(
                    schema::Format::for_path(&file.path).expect("validated format"),
                    &pipeline.evidence_blob(version)?,
                )
            })
            .transpose()?;
        let exact = version.is_some();
        let mut key = serde_json::to_value(&file.key)?;
        if let Some((schema, declaration)) = schema.as_ref().zip(file.key.as_ref()) {
            let missing = schema.missing_csv_key_fields(&declaration.fields);
            if !missing.is_empty() {
                key["status"] = json!("invalid");
                key["missing_fields"] = json!(missing);
            }
        }
        let mut metrics = Vec::new();
        for metric in &file.metrics {
            let status = if metric_budget >= 256 << 10 {
                metric_budget -= 256 << 10;
                saved_metric(pipeline, snapshot, metric)?
            } else {
                json!({"name": metric.name, "unit": metric.unit, "definition": metric.definition,
                    "coverage": "unknown", "value": null, "unknown_reason": "snapshot_byte_limit"})
            };
            metrics.push(status);
        }
        datasets::put(
            db,
            snapshot,
            &id,
            json!({
                "namespace": file.namespace, "name": file.name,
                "source": {"kind": "file", "locator": file.path},
                "file_version": version,
            }),
            exact,
            json!({
                "coverage": if exact { "complete" } else { "unknown" }, "version_exact": exact,
                "schema": schema, "key": key, "metrics": metrics, "producer": file.producer,
            }),
        )?;
    }
    Ok(())
}
