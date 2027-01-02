mod coco;
mod dataset_metadata;
mod datasets;
mod discovery;
mod interop;
mod profile;
mod query;
mod schema;
mod trace;
mod unique_json;
mod versioned;

use crate::{
    pipeline::{Files, Pipeline, Version},
    tree, Result,
};
use clap::Subcommand;
use rusqlite::{params, Connection, OpenFlags, OptionalExtension, TransactionBehavior};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};

const EXTRACTOR: &str = "graph/4";
const PREVIOUS_EXTRACTOR: &str = "graph/3";
const COCO_EXTRACTOR: &str = "coco/1";
const CONFIG: &str = "onedp-graph.json";
const MAX_COCO: u64 = 32 << 20;
const MAX_COCO_PER_SNAPSHOT: u64 = 64 << 20;
const MAX_IMAGE: u64 = 32 << 20;
const MAX_PATH: usize = 512;

#[derive(Subcommand)]
pub(crate) enum Command {
    /// Compare selected evidence at two run after snapshots.
    Trace(trace::Selection),
    /// Summarize a saved CSV or JSON record array, optionally against an earlier snapshot.
    Profile {
        snapshot: i64,
        path: String,
        #[arg(long)]
        from: Option<i64>,
    },
    /// Build the graph for a saved snapshot.
    Index {
        snapshot: i64,
        /// Reread snapshot evidence and refresh extraction results.
        #[arg(long)]
        rebuild: bool,
    },
    /// Inspect candidate COCO datasets and schema metadata in a saved snapshot.
    Discover {
        /// Snapshot number. Defaults to the latest.
        snapshot: Option<i64>,
        #[arg(long, default_value_t = 20, value_parser = clap::value_parser!(u32).range(1..=100))]
        limit: u32,
    },
    /// List dbt and OpenLineage evidence in a saved graph.
    Interop {
        snapshot: i64,
        #[arg(long, default_value_t = 20, value_parser = clap::value_parser!(u32).range(1..=100))]
        limit: u32,
    },
    /// Write reported OpenLineage RunEvents as JSON Lines to stdout.
    ExportOpenlineage {
        snapshot: i64,
        #[arg(long, default_value_t = 0)]
        offset: usize,
        #[arg(long, default_value_t = 100, value_parser = clap::value_parser!(u32).range(1..=100))]
        limit: u32,
    },
    /// Summarize COCO dataset coverage and list COCO entity IDs.
    Context {
        snapshot: i64,
        #[arg(long)]
        dataset: Option<String>,
        #[arg(long, default_value_t = 20, value_parser = clap::value_parser!(u32).range(1..=100))]
        limit: u32,
    },
    /// List or compare indexed dataset versions.
    Datasets {
        snapshot: i64,
        #[arg(long, conflicts_with = "after")]
        id: Option<String>,
        #[arg(long, requires = "id")]
        from: Option<i64>,
        #[arg(long)]
        after: Option<String>,
        #[arg(long, default_value_t = 20, value_parser = clap::value_parser!(u32).range(1..=100))]
        limit: u32,
    },
    /// Show the evidence behind one entity.
    Explain {
        snapshot: i64,
        entity: String,
        #[arg(long, default_value_t = 20, value_parser = clap::value_parser!(u32).range(1..=100))]
        limit: u32,
    },
    /// List one-hop relationships for an entity.
    Neighbors {
        snapshot: i64,
        entity: String,
        #[arg(long, default_value_t = 20, value_parser = clap::value_parser!(u32).range(1..=100))]
        limit: u32,
    },
    /// Compare two pinned snapshots.
    Changes {
        from: i64,
        to: i64,
        #[arg(long)]
        dataset: Option<String>,
        #[arg(long, default_value_t = 20, value_parser = clap::value_parser!(u32).range(1..=100))]
        limit: u32,
    },
    /// Compare an entity and its direct relationships in two snapshots.
    Impact {
        from: i64,
        to: i64,
        entity: String,
        #[arg(long, default_value_t = 20, value_parser = clap::value_parser!(u32).range(1..=100))]
        limit: u32,
    },
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Coverage {
    Complete,
    Partial,
    Missing,
}

#[derive(Serialize, Deserialize)]
struct Graph {
    config: Source,
    datasets: BTreeMap<String, Dataset>,
    discovery: discovery::Report,
    #[serde(default)]
    interoperability: Option<interop::Interop>,
}

trait Paths {
    fn contains(&self, path: &str) -> Result<bool>;
    fn matching(&self, name: &str, visit: &mut dyn FnMut(&str) -> Result<()>) -> Result<()>;
}

impl Paths for Files {
    fn contains(&self, path: &str) -> Result<bool> {
        Ok(self.contains_key(path))
    }
    fn matching(&self, name: &str, visit: &mut dyn FnMut(&str) -> Result<()>) -> Result<()> {
        for path in self.keys().filter(|p| p.ends_with(name)) {
            visit(path)?;
        }
        Ok(())
    }
}

impl Graph {
    fn interop(&self, snapshot: i64) -> Result<&interop::Interop> {
        self.interoperability.as_ref().ok_or_else(|| format!(
            "snapshot {snapshot} has no interoperability projection; run onedp graph index {snapshot}"
        ).into())
    }
}

#[derive(Serialize, Deserialize)]
struct Dataset {
    annotations: Source,
    image_coverage: Coverage,
    category_coverage: Coverage,
    annotation_coverage: Coverage,
    unresolved_annotations: usize,
    unresolved_transformations: usize,
    images: BTreeMap<i64, Image>,
    categories: BTreeMap<i64, String>,
    instances: BTreeMap<i64, coco::CocoAnnotation>,
}

#[derive(Serialize, Deserialize)]
struct Image {
    path: String,
    digest: String,
    file: Source,
    pixels: Option<Pixels>,
    declared: Option<Transformation>,
}

#[derive(Serialize, Deserialize)]
struct Pixels {
    width: u32,
    height: u32,
    digest: String,
    flipped_digest: String,
}

#[derive(Serialize, Deserialize)]
struct Source {
    path: String,
    digest: Option<String>,
    status: SourceStatus,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum SourceStatus {
    Available,
    Missing,
    Invalid,
    TooLarge,
    PixelsUnavailable,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    #[serde(default, deserialize_with = "configured_datasets")]
    datasets: Option<Vec<DatasetConfig>>,
    dataset_sources: Option<dataset_metadata::Sources>,
}

fn configured_datasets<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<Vec<DatasetConfig>>, D::Error> {
    Vec::deserialize(deserializer).map(Some)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DatasetConfig {
    id: String,
    annotations: String,
    images: String,
    #[serde(default)]
    transformations: Vec<Declaration>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Declaration {
    image_id: i64,
    kind: Transformation,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Transformation {
    HorizontalFlip,
    ColorUpdate,
}

fn valid_dataset(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn valid_evidence_path(path: &str) -> bool {
    path.len() <= MAX_PATH && !path.contains(['\\', '\0']) && tree::valid_path(path)
}

impl Config {
    fn valid(&self) -> bool {
        let mut ids = BTreeSet::new();
        let datasets = self.datasets.as_deref().unwrap_or_default();
        (self.datasets.is_some() || self.dataset_sources.is_some())
            && self
                .dataset_sources
                .as_ref()
                .is_none_or(dataset_metadata::Sources::valid)
            && datasets.len() <= 100
            && datasets.iter().all(|dataset| {
                let mut images = BTreeSet::new();
                valid_dataset(&dataset.id)
                    && ids.insert(&dataset.id)
                    && valid_evidence_path(&dataset.annotations)
                    && (dataset.images == "." || valid_evidence_path(&dataset.images))
                    && dataset
                        .transformations
                        .iter()
                        .all(|claim| images.insert(claim.image_id))
            })
    }
}

impl Source {
    fn new(path: &str, version: Option<&Version>) -> Self {
        Self {
            path: path.to_owned(),
            digest: version.map(|entry| entry.digest.clone()),
            status: if version.is_some() {
                SourceStatus::Available
            } else {
                SourceStatus::Missing
            },
        }
    }
}

pub(crate) fn execute(pipeline: &Pipeline, command: Command) -> Result<()> {
    if let Command::ExportOpenlineage {
        snapshot,
        offset,
        limit,
    } = command
    {
        let db = open(pipeline, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let graph = load(pipeline, &db, snapshot, Scope::Interop)?;
        let evidence = graph.interop(snapshot)?;
        let (emitted, remaining) = evidence.export(offset, limit, std::io::stdout().lock())?;
        if emitted == 0 {
            eprintln!("onedp: no accepted OpenLineage RunEvents at this offset");
        }
        if evidence.export_has_gaps() {
            eprintln!("onedp: export has evidence gaps; see onedp graph interop {snapshot}");
        }
        if remaining > 0 {
            eprintln!(
                "onedp: {remaining} more reported events; use --offset {}",
                offset + limit as usize
            );
        }
        return Ok(());
    }
    let result = match command {
        Command::Trace(selection) => return selection.execute(pipeline),
        Command::Profile {
            snapshot,
            path,
            from,
        } => profile::compare(pipeline, &path, from, snapshot)?,
        Command::Index { snapshot, rebuild } => {
            serde_json::to_value(index(pipeline, snapshot, rebuild)?)?
        }
        Command::Discover { snapshot, limit } => {
            discover(pipeline, pipeline.require_snapshot(snapshot)?, limit)?
        }
        command => query::execute(pipeline, command)?,
    };
    use std::io::Write;
    writeln!(
        std::io::stdout().lock(),
        "{}",
        serde_json::to_string_pretty(&result)?
    )?;
    Ok(())
}

fn open(pipeline: &Pipeline, access: OpenFlags) -> Result<Connection> {
    let path = pipeline.graph_path();
    match path.symlink_metadata() {
        Ok(metadata) if !metadata.is_file() => {
            return Err("graph.sqlite3 must be a regular file".into());
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            if access == OpenFlags::SQLITE_OPEN_READ_ONLY {
                return Err("graph is missing; run onedp graph index SNAPSHOT".into());
            }
        }
        Err(error) => return Err(error.into()),
    }
    let db = Connection::open_with_flags(path, access | OpenFlags::SQLITE_OPEN_NOFOLLOW)?;
    db.busy_timeout(Duration::from_secs(10))?;
    Ok(db)
}

fn fingerprint(files: &Files) -> Result<String> {
    Ok(coco::digest(&serde_json::to_vec(files)?))
}

fn discover(pipeline: &Pipeline, snapshot: i64, limit: u32) -> Result<Value> {
    let (config_status, report) = if let Some(root) = pipeline.manifest_root(snapshot)? {
        let mut result = None;
        if pipeline.graph_path().try_exists()? {
            let db = open(pipeline, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            result = versioned::discovery(&db, snapshot, &root)?;
            if result.is_none() && has_legacy(&db, snapshot)? {
                result =
                    read_projection(&db, snapshot, &pipeline.snapshot_files(snapshot)?, false)?
                        .map(|g| (g.config.status, g.discovery));
            }
        }
        match result {
            Some(report) => report,
            None => versioned::cold_discovery(pipeline, snapshot)?,
        }
    } else {
        legacy_discovery(pipeline, snapshot)?
    };
    Ok(json!({
        "schema_version": 1, "snapshot": snapshot, "extractor": EXTRACTOR,
        "config_status": config_status, "scan_truncated": report.truncated,
        "sources": query::page(report.sources, limit),
    }))
}

fn legacy_discovery(
    pipeline: &Pipeline,
    snapshot: i64,
) -> Result<(SourceStatus, discovery::Report)> {
    let files = pipeline.snapshot_files(snapshot)?;
    let indexed = if pipeline.graph_path().try_exists()? {
        let db = open(pipeline, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        read_projection(&db, snapshot, &files, false)?
    } else {
        None
    };
    Ok(if let Some(graph) = indexed {
        (graph.config.status, graph.discovery)
    } else {
        let mut indexer = Indexer {
            pipeline,
            db: None,
            rebuild: false,
            reused: 0,
            extracted: 0,
        };
        let (config, configured) = indexer.config(&files)?;
        let (report, _) = discovery::scan(
            &mut indexer,
            &files,
            &files,
            &configured,
            config.status == SourceStatus::Missing,
            |_, _| {},
        )?;
        (config.status, report)
    })
}

#[derive(Serialize)]
pub(crate) struct IndexReport {
    schema_version: u32,
    snapshot: i64,
    extractor: &'static str,
    config_status: SourceStatus,
    datasets: usize,
    pub extracted: usize,
    pub reused: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    manifest_changes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    image_paths_checked: Option<usize>,
}

pub(crate) fn index(pipeline: &Pipeline, snapshot: i64, rebuild: bool) -> Result<IndexReport> {
    pipeline.require_snapshot(Some(snapshot))?;
    let root = pipeline.manifest_root(snapshot)?;
    let mut db = open(
        pipeline,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE,
    )?;
    db.pragma_update(None, "synchronous", "FULL")?;
    if root.is_some() {
        db.pragma_update(None, "temp_store", "FILE")?;
        db.pragma_update(None, "cache_size", -512)?;
    }
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS extraction (
            extractor TEXT NOT NULL,
            kind TEXT NOT NULL,
            digest TEXT NOT NULL,
            payload TEXT NOT NULL,
            PRIMARY KEY (extractor, kind, digest)
         );
         CREATE TABLE IF NOT EXISTS graphs (
            snapshot INTEGER NOT NULL,
            extractor TEXT NOT NULL,
            fingerprint TEXT NOT NULL,
            payload TEXT NOT NULL,
            PRIMARY KEY (snapshot, extractor)
         );",
    )?;
    if let Some(root) = root {
        let result = versioned::index(pipeline, snapshot, &root, rebuild, &tx)?;
        tx.commit()?;
        return Ok(result);
    }
    let files = pipeline.snapshot_files(snapshot)?;
    let mut indexer = Indexer {
        pipeline,
        db: Some(&tx),
        rebuild,
        reused: 0,
        extracted: 0,
    };
    let graph = indexer.build(&files)?;
    if datasets::start(&tx, snapshot, rebuild)? {
        datasets::coco_entries(&tx, snapshot, graph.datasets.keys())?;
        dataset_metadata::index(pipeline, &tx, snapshot)?;
        datasets::finish(&tx, snapshot)?;
    }
    tx.execute(
        "INSERT OR REPLACE INTO graphs VALUES (?1, ?2, ?3, ?4)",
        params![
            snapshot,
            EXTRACTOR,
            fingerprint(&files)?,
            serde_json::to_string(&graph)?
        ],
    )?;
    let result = IndexReport {
        schema_version: 1,
        snapshot,
        extractor: EXTRACTOR,
        config_status: graph.config.status,
        datasets: graph.datasets.len(),
        extracted: indexer.extracted,
        reused: indexer.reused,
        manifest_changes: None,
        image_paths_checked: None,
    };
    tx.commit()?;
    Ok(result)
}

struct Indexer<'a> {
    pipeline: &'a Pipeline,
    db: Option<&'a Connection>,
    rebuild: bool,
    reused: usize,
    extracted: usize,
}

impl Indexer<'_> {
    fn extract<T: Serialize + DeserializeOwned>(
        &mut self,
        extractor: &str,
        kind: &str,
        version: &Version,
        extract: impl FnOnce(&Pipeline, &Version) -> Result<T>,
    ) -> Result<T> {
        let Some(db) = self.db else {
            return extract(self.pipeline, version);
        };
        if !self.rebuild {
            let cached: Option<String> = db.query_row(
                "SELECT payload FROM extraction WHERE extractor = ?1 AND kind = ?2 AND digest = ?3",
                params![extractor, kind, version.digest],
                |row| row.get(0),
            ).optional()?;
            if let Some(cached) = cached {
                self.reused += 1;
                return Ok(serde_json::from_str(&cached)?);
            }
        }
        let extracted = extract(self.pipeline, version)?;
        db.execute(
            "INSERT OR REPLACE INTO extraction VALUES (?1, ?2, ?3, ?4)",
            params![
                extractor,
                kind,
                version.digest,
                serde_json::to_string(&extracted)?
            ],
        )?;
        self.extracted += 1;
        Ok(extracted)
    }

    fn extract_coco(&mut self, version: &Version) -> Result<coco::Coco> {
        self.extract(COCO_EXTRACTOR, "instances", version, |pipeline, version| {
            coco::extract(&pipeline.evidence_bytes(version)?)
        })
    }

    fn config(&self, files: &Files) -> Result<(Source, Vec<DatasetConfig>)> {
        let version = files.get(CONFIG);
        let mut source = Source::new(CONFIG, version);
        let Some(version) = version else {
            return Ok((source, Vec::new()));
        };
        if version.size > 64 << 10 {
            source.status = SourceStatus::TooLarge;
            return Ok((source, Vec::new()));
        }
        let config = match serde_json::from_slice::<Config>(&self.pipeline.evidence_bytes(version)?)
        {
            Ok(config) if config.valid() => config.datasets.unwrap_or_default(),
            _ => {
                source.status = SourceStatus::Invalid;
                Vec::new()
            }
        };
        Ok((source, config))
    }

    fn build(&mut self, files: &Files) -> Result<Graph> {
        let (config, configured) = self.config(files)?;
        let mut inferred = Vec::new();
        let (discovery, _) = discovery::scan(
            self,
            files,
            files,
            &configured,
            config.status == SourceStatus::Missing,
            |c, data| inferred.push((c, data)),
        )?;
        let mut graph = Graph {
            config,
            datasets: BTreeMap::new(),
            discovery,
            interoperability: Some(interop::Interop::build(self, files)?),
        };
        let mut remaining_coco = MAX_COCO_PER_SNAPSHOT;
        for config in configured {
            let dataset = self.dataset(files, &config, &mut remaining_coco)?;
            graph.datasets.insert(config.id, dataset);
        }
        for (config, coco) in inferred {
            let source = Source::new(&config.annotations, files.get(&config.annotations));
            let dataset = self.project_coco(files, &config, source, coco)?;
            graph.datasets.insert(config.id, dataset);
        }
        Ok(graph)
    }

    fn dataset(
        &mut self,
        files: &Files,
        config: &DatasetConfig,
        remaining_coco: &mut u64,
    ) -> Result<Dataset> {
        let version = files.get(&config.annotations);
        let allowed = allow_coco(version, remaining_coco);
        let (source, coco) = self.annotations(config, version, allowed)?;
        self.project_coco(files, config, source, coco)
    }

    fn annotations(
        &mut self,
        config: &DatasetConfig,
        version: Option<&Version>,
        allowed: bool,
    ) -> Result<(Source, coco::Coco)> {
        let mut source = Source::new(&config.annotations, version);
        let coco = match version {
            Some(version) if allowed => self.extract_coco(version)?,
            Some(_) => {
                source.status = SourceStatus::TooLarge;
                coco::Coco::default()
            }
            None => coco::Coco::default(),
        };
        if source.status == SourceStatus::Available
            && [
                coco.images.coverage,
                coco.categories.coverage,
                coco.annotations.coverage,
            ]
            .contains(&Coverage::Missing)
        {
            source.status = SourceStatus::Invalid;
        }
        Ok((source, coco))
    }

    fn project_coco(
        &mut self,
        files: &Files,
        config: &DatasetConfig,
        source: Source,
        coco: coco::Coco,
    ) -> Result<Dataset> {
        let mut dataset = structure(config, source, coco);
        for image in dataset.images.values_mut() {
            let version = files.get(&image.path);
            image.pixels = self.pixels(version)?;
            image.file = image_source(&image.path, version, &image.pixels);
        }
        Ok(dataset)
    }

    fn pixels(&mut self, version: Option<&Version>) -> Result<Option<Pixels>> {
        match version {
            Some(v) if v.size <= MAX_IMAGE => {
                self.extract(COCO_EXTRACTOR, "pixels", v, |pipeline, v| {
                    Ok(coco::pixels(&pipeline.evidence_bytes(v)?))
                })
            }
            _ => Ok(None),
        }
    }
}

fn allow_coco(version: Option<&Version>, remaining: &mut u64) -> bool {
    if let Some(v) = version {
        if v.size <= MAX_COCO && v.size <= *remaining {
            *remaining -= v.size;
            return true;
        }
    }
    false
}

fn image_source(path: &str, version: Option<&Version>, pixels: &Option<Pixels>) -> Source {
    let mut source = Source::new(path, version);
    if let Some(v) = version {
        if v.size > MAX_IMAGE {
            source.status = SourceStatus::TooLarge;
        } else if pixels.is_none() {
            source.status = SourceStatus::PixelsUnavailable;
        }
    }
    source
}

fn structure(config: &DatasetConfig, source: Source, coco: coco::Coco) -> Dataset {
    let mut declarations: BTreeMap<_, _> = config
        .transformations
        .iter()
        .map(|claim| (claim.image_id, claim.kind))
        .collect();
    let mut images = BTreeMap::new();
    for (id, entry) in coco.images.rows {
        let path = if config.images == "." {
            entry.path
        } else {
            format!("{}/{}", config.images, entry.path)
        };
        let file = Source::new(&path, None);
        images.insert(
            id,
            Image {
                path,
                digest: entry.digest,
                file,
                pixels: None,
                declared: declarations.remove(&id),
            },
        );
    }
    let unresolved_annotations = coco
        .annotations
        .rows
        .values()
        .filter(|annotation| {
            !images.contains_key(&annotation.image)
                || !coco.categories.rows.contains_key(&annotation.category)
        })
        .count();
    Dataset {
        annotations: source,
        image_coverage: coco.images.coverage,
        category_coverage: coco.categories.coverage,
        annotation_coverage: coco.annotations.coverage,
        unresolved_annotations,
        unresolved_transformations: declarations.len(),
        images,
        categories: coco.categories.rows,
        instances: coco.annotations.rows,
    }
}

fn has_legacy(db: &Connection, snapshot: i64) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM graphs WHERE snapshot=?1)",
        [snapshot],
        |r| r.get(0),
    )?)
}

#[derive(Clone, Copy)]
enum Scope<'a> {
    All,
    Dataset(&'a str),
    Interop,
}
impl Scope<'_> {
    fn includes(self, name: &str) -> bool {
        match self {
            Self::All => true,
            Self::Dataset(id) => id == name,
            Self::Interop => false,
        }
    }
}
fn load(pipeline: &Pipeline, db: &Connection, snapshot: i64, scope: Scope<'_>) -> Result<Graph> {
    if let Some(root) = pipeline.manifest_root(snapshot)? {
        if let Some(graph) = versioned::load(pipeline, db, snapshot, &root, scope)? {
            return Ok(graph);
        }
        if !has_legacy(db, snapshot)? {
            return Err(format!(
                "snapshot {snapshot} is not indexed; run onedp graph index {snapshot}"
            )
            .into());
        }
    }
    let files = pipeline.snapshot_files(snapshot)?;
    read_projection(db, snapshot, &files, true)?.ok_or_else(|| {
        format!("snapshot {snapshot} is not indexed; run onedp graph index {snapshot}").into()
    })
}

fn read_projection(
    db: &Connection,
    snapshot: i64,
    files: &Files,
    allow_previous: bool,
) -> Result<Option<Graph>> {
    let expected = fingerprint(files)?;
    let payload: Option<String> = db
        .query_row(
            "SELECT payload FROM graphs WHERE snapshot = ?1 AND fingerprint = ?2
          AND (extractor = ?3 OR (?4 AND extractor = ?5))
          ORDER BY (extractor = ?3) DESC LIMIT 1",
            params![
                snapshot,
                expected,
                EXTRACTOR,
                allow_previous,
                PREVIOUS_EXTRACTOR
            ],
            |row| row.get(0),
        )
        .optional()?;
    Ok(payload.as_deref().map(serde_json::from_str).transpose()?)
}
