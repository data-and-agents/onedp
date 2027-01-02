//! The path index is a disposable view of one pinned manifest. Projection parts
//! are immutable. A single graph transaction moves the view and publishes a
//! descriptor; historical queries use their own manifest for image versions.
use super::*;
use crate::graph::schema::Format;

const OTHER: u32 = 0;
const DISCOVERY_SOURCE: u32 = 1;
const INTEROP_SOURCE: u32 = 2;
const INVALID_INTEROP_PATH: u32 = 3;

// Config parsing affects the cached descriptor independently of the graph JSON format.
const DESCRIPTOR_EXTRACTOR: &str = "graph/4-dataset-sources/1";

const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS graph_paths(path TEXT PRIMARY KEY,digest TEXT NOT NULL,
      size INTEGER NOT NULL,kind INTEGER NOT NULL,basename TEXT NOT NULL) WITHOUT ROWID;
    CREATE INDEX IF NOT EXISTS graph_path_kind ON graph_paths(kind,path);
    CREATE INDEX IF NOT EXISTS graph_path_name ON graph_paths(basename);
    CREATE TABLE IF NOT EXISTS graph_cursor(singleton INTEGER PRIMARY KEY CHECK(singleton=1),
      snapshot INTEGER NOT NULL,root TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS graph_parts(hash TEXT PRIMARY KEY,payload BLOB NOT NULL);
    CREATE TABLE IF NOT EXISTS graph_pixels(extractor TEXT NOT NULL,digest TEXT NOT NULL,
      part TEXT NOT NULL,PRIMARY KEY(extractor,digest)) WITHOUT ROWID;
    CREATE TABLE IF NOT EXISTS graph_image_paths(part TEXT NOT NULL,path TEXT NOT NULL,
      uses INTEGER NOT NULL,PRIMARY KEY(part,path)) WITHOUT ROWID;
    CREATE TABLE IF NOT EXISTS graph_versions(root TEXT NOT NULL,extractor TEXT NOT NULL,
      descriptor TEXT NOT NULL,PRIMARY KEY(root,extractor));
    CREATE TABLE IF NOT EXISTS graph_pins(snapshot INTEGER PRIMARY KEY,root TEXT NOT NULL);";

#[derive(Clone, Serialize, Deserialize)]
struct Part {
    key: String,
    hash: String,
    calls: usize,
}

#[derive(Serialize, Deserialize)]
struct DatasetPart {
    base: Part,
    image_calls: usize,
}

#[derive(Serialize, Deserialize)]
struct DiscoveryPart {
    part: Part,
    inferred: Vec<DatasetConfig>,
    samples: BTreeSet<String>,
}

#[derive(Serialize, Deserialize)]
struct Descriptor {
    config: Source,
    discovery: DiscoveryPart,
    interop: Part,
    datasets: BTreeMap<String, DatasetPart>,
}

fn key(value: &impl Serialize) -> Result<String> {
    Ok(coco::digest(&serde_json::to_vec(value)?))
}

fn store(db: &Connection, value: &impl Serialize) -> Result<String> {
    let bytes = serde_json::to_vec(value)?;
    let hash = coco::digest(&bytes);
    db.prepare_cached("INSERT INTO graph_parts VALUES(?1,?2) ON CONFLICT(hash) DO UPDATE SET payload=excluded.payload
        WHERE graph_parts.payload!=excluded.payload")?
        .execute(params![hash, bytes])?;
    Ok(hash)
}

fn part<T: DeserializeOwned>(db: &Connection, hash: &str) -> Result<T> {
    let mut stmt = db.prepare_cached("SELECT payload FROM graph_parts WHERE hash=?1")?;
    let mut rows = stmt.query([hash])?;
    let row = rows
        .next()?
        .ok_or("missing graph component; rebuild the index")?;
    let bytes = row.get_ref(0)?.as_blob()?;
    if coco::digest(bytes) != hash {
        return Err("graph component failed verification".into());
    }
    Ok(serde_json::from_slice(bytes)?)
}

struct PathIndex<'a>(&'a Connection);

impl Paths for PathIndex<'_> {
    fn contains(&self, path: &str) -> Result<bool> {
        Ok(self
            .0
            .prepare_cached("SELECT EXISTS(SELECT 1 FROM graph_paths WHERE path=?1)")?
            .query_row([path], |r| r.get(0))?)
    }
    fn matching(&self, name: &str, visit: &mut dyn FnMut(&str) -> Result<()>) -> Result<()> {
        let mut stmt = self
            .0
            .prepare_cached("SELECT path FROM graph_paths WHERE basename=?1")?;
        let mut rows = stmt.query([basename(name)])?;
        while let Some(row) = rows.next()? {
            visit(row.get_ref(0)?.as_str()?)?;
        }
        Ok(())
    }
}

fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

impl PathIndex<'_> {
    fn write(&self, path: &str, version: &Version) -> Result<()> {
        let kind = if interop::artifact(path).is_some() {
            if valid_evidence_path(path) {
                INTEROP_SOURCE
            } else {
                INVALID_INTEROP_PATH
            }
        } else if path != CONFIG
            && path != tree::CONFIG
            && valid_evidence_path(path)
            && Format::for_path(path).is_some()
        {
            DISCOVERY_SOURCE
        } else {
            OTHER
        };
        self.0
            .prepare_cached("INSERT OR REPLACE INTO graph_paths VALUES(?1,?2,?3,?4,?5)")?
            .execute(params![
                path,
                version.digest,
                i64::try_from(version.size)?,
                kind,
                basename(path)
            ])?;
        Ok(())
    }
    fn get(&self, path: &str) -> Result<Option<Version>> {
        Ok(self
            .0
            .prepare_cached("SELECT digest,size FROM graph_paths WHERE path=?1")?
            .query_row([path], |r| {
                Ok(Version {
                    digest: r.get(0)?,
                    size: crate::pipeline::sql_u64(r, 1)?,
                    executable: false,
                })
            })
            .optional()?)
    }
    fn first(&self, kind: u32, limit: usize) -> Result<Files> {
        let mut stmt = self.0.prepare_cached(
            "SELECT path,digest,size,0 FROM graph_paths WHERE kind=?1 ORDER BY path LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![kind, i64::try_from(limit)?], crate::pipeline::entry)?;
        Ok(rows.collect::<rusqlite::Result<Files>>()?)
    }
    fn config(&self, indexer: &Indexer<'_>) -> Result<(Source, Vec<DatasetConfig>)> {
        let mut files = Files::new();
        if let Some(v) = self.get(CONFIG)? {
            files.insert(CONFIG.into(), v);
        }
        indexer.config(&files)
    }
    fn candidates(&self, configured: &[DatasetConfig]) -> Result<Files> {
        let mut files = self.first(DISCOVERY_SOURCE, discovery::MAX_CANDIDATES + 1)?;
        for ds in configured {
            if let Some(v) = self.get(&ds.annotations)? {
                files.insert(ds.annotations.clone(), v);
            }
        }
        Ok(files)
    }
    fn artifacts(&self) -> Result<Files> {
        let mut files = self.first(INTEROP_SOURCE, interop::MAX_FILES + 1)?;
        files.extend(self.first(INVALID_INTEROP_PATH, 1)?);
        Ok(files)
    }
}

fn descriptor(db: &Connection, root: &str, allow_previous: bool) -> Result<Option<Descriptor>> {
    let hash: Option<String> = db
        .query_row(
            "SELECT descriptor FROM graph_versions WHERE root=?1
             AND (extractor=?2 OR (?3 AND extractor=?4))
             ORDER BY (extractor=?2) DESC LIMIT 1",
            params![root, DESCRIPTOR_EXTRACTOR, allow_previous, EXTRACTOR],
            |r| r.get(0),
        )
        .optional()?;
    hash.map(|h| part(db, &h)).transpose()
}

fn pinned(db: &Connection, id: i64, root: &str) -> Result<Option<Descriptor>> {
    let exists: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='graph_pins')",
        [],
        |r| r.get(0),
    )?;
    if exists
        && db.query_row(
            "SELECT EXISTS(SELECT 1 FROM graph_pins WHERE snapshot=?1 AND root=?2)",
            params![id, root],
            |r| r.get::<_, bool>(0),
        )?
    {
        return descriptor(db, root, true);
    }
    Ok(None)
}

fn advance(
    pipeline: &Pipeline,
    db: &Connection,
    id: i64,
    root: &str,
    rebuild: bool,
) -> Result<(Option<Descriptor>, u64)> {
    db.execute_batch(
        "CREATE TEMP TABLE changed(path TEXT PRIMARY KEY,basename TEXT NOT NULL,
        membership INTEGER NOT NULL, was_image INTEGER NOT NULL) WITHOUT ROWID;
        CREATE INDEX temp.changed_names ON changed(basename) WHERE membership=1;
        PRAGMA temp.cache_size=-128;",
    )?;
    let previous: Option<(i64, String)> = db
        .query_row(
            "SELECT snapshot,root FROM graph_cursor WHERE singleton=1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let paths = PathIndex(db);
    let mut base = None;
    let previous = match previous {
        Some((old, hash)) if !rebuild && pipeline.matches_manifest(old, &hash)? => {
            Some((old, hash))
        }
        _ => None,
    };
    let changed = if let Some((old, old_root)) = previous {
        base = descriptor(db, &old_root, false)?;
        pipeline.visit_manifest_changes(old, id, |path, a, b| {
            if a.map(|v| (&v.digest, v.size)) == b.map(|v| (&v.digest, v.size)) {
                return Ok(());
            }
            db.prepare_cached("INSERT INTO changed VALUES(?1,?2,?3,?4)")?
                .execute(params![
                    path,
                    basename(path),
                    a.is_none() || b.is_none(),
                    a.is_some_and(|v| v.size <= MAX_IMAGE)
                ])?;
            if let Some(v) = b {
                paths.write(path, v)?;
            } else {
                db.prepare_cached("DELETE FROM graph_paths WHERE path=?1")?
                    .execute([path])?;
            }
            Ok(())
        })?
    } else {
        db.execute("DELETE FROM graph_paths", [])?;
        let mut count = 0;
        pipeline.visit_manifest(id, |path, v| {
            count += 1;
            paths.write(path, v)
        })?;
        count
    };
    db.execute(
        "INSERT OR REPLACE INTO graph_cursor VALUES(1,?1,?2)",
        params![id, root],
    )?;
    Ok((base, changed))
}

fn calls(indexer: &Indexer<'_>) -> usize {
    indexer.reused + indexer.extracted
}

fn discover_part(
    indexer: &mut Indexer<'_>,
    paths: &PathIndex<'_>,
    configured: &[DatasetConfig],
    infer: bool,
    prior: Option<DiscoveryPart>,
) -> Result<DiscoveryPart> {
    let files = paths.candidates(configured)?;
    let key = key(&(&files, configured, infer))?;
    if let Some(prior) = prior.filter(|p| p.part.key == key) {
        let mut dirty = false;
        let mut stmt = paths.0.prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM changed WHERE basename=?1 AND membership=1)",
        )?;
        for name in &prior.samples {
            if stmt.query_row([basename(name)], |r| r.get::<_, bool>(0))? {
                dirty = true;
                break;
            }
        }
        if !dirty {
            indexer.reused += prior.part.calls;
            return Ok(prior);
        }
    }
    let before = calls(indexer);
    let mut inferred = Vec::new();
    let (report, samples) =
        discovery::scan(indexer, &files, paths, configured, infer, |config, _| {
            inferred.push(config)
        })?;
    Ok(DiscoveryPart {
        part: Part {
            key,
            hash: store(paths.0, &report)?,
            calls: calls(indexer) - before,
        },
        inferred,
        samples,
    })
}

fn interop_part(
    indexer: &mut Indexer<'_>,
    paths: &PathIndex<'_>,
    prior: Option<Part>,
) -> Result<Part> {
    let files = paths.artifacts()?;
    let key = key(&files)?;
    if let Some(part) = prior.filter(|p| p.key == key) {
        indexer.reused += part.calls;
        return Ok(part);
    }
    let before = calls(indexer);
    let interop = interop::Interop::build(indexer, &files)?;
    Ok(Part {
        key,
        hash: store(paths.0, &interop)?,
        calls: calls(indexer) - before,
    })
}

fn observe_pixels(db: &Connection, indexer: &mut Indexer<'_>, v: &Version) -> Result<()> {
    if !indexer.rebuild
        && db
            .prepare_cached(
                "SELECT EXISTS(SELECT 1 FROM graph_pixels WHERE extractor=?1 AND digest=?2)",
            )?
            .query_row(params![COCO_EXTRACTOR, v.digest], |r| r.get::<_, bool>(0))?
    {
        indexer.reused += 1;
        return Ok(());
    }
    let pixels = coco::pixels(&indexer.pipeline.evidence_bytes(v)?);
    let hash = store(db, &pixels)?;
    db.prepare_cached("INSERT OR REPLACE INTO graph_pixels VALUES(?1,?2,?3)")?
        .execute(params![COCO_EXTRACTOR, v.digest, hash])?;
    indexer.extracted += 1;
    Ok(())
}

// Static COCO evidence is shared by annotation and configuration. Image bytes
// belong to the pinned manifest. Only changed paths need new pixel extraction.
fn dataset_part(
    indexer: &mut Indexer<'_>,
    paths: &PathIndex<'_>,
    config: &DatasetConfig,
    allowed: bool,
    inferred: bool,
    prior: Option<&DatasetPart>,
    checked: &mut usize,
) -> Result<DatasetPart> {
    let db = paths.0;
    let version = paths.get(&config.annotations)?;
    let key = key(&(config, &version, allowed, inferred))?;
    let retained = prior.filter(|p| p.base.key == key);
    let base = if let Some(previous) = retained {
        indexer.reused += previous.base.calls;
        previous.base.clone()
    } else {
        let before = calls(indexer);
        let (source, coco) = if inferred {
            let v = version.as_ref().ok_or("inferred annotations missing")?;
            let coco: String = db.query_row(
                "SELECT payload FROM extraction WHERE extractor=?1 AND kind='instances' AND digest=?2",
                params![COCO_EXTRACTOR, v.digest],
                |r| r.get(0),
            )?;
            (
                Source::new(&config.annotations, Some(v)),
                serde_json::from_str(&coco)?,
            )
        } else {
            indexer.annotations(config, version.as_ref(), allowed)?
        };
        let dataset = structure(config, source, coco);
        let hash = store(db, &dataset)?;
        // Rebuilding this reverse index is idempotent even if identical static
        // evidence already belongs to another snapshot or dataset.
        db.execute("DELETE FROM graph_image_paths WHERE part=?1", [&hash])?;
        let mut insert = db.prepare_cached(
            "INSERT INTO graph_image_paths VALUES(?1,?2,1)
            ON CONFLICT(part,path) DO UPDATE SET uses=uses+1",
        )?;
        for image in dataset.images.values() {
            insert.execute(params![hash, image.path])?;
        }
        Part {
            key,
            hash,
            calls: calls(indexer) - before,
        }
    };
    let sql = if retained.is_some() {
        "SELECT c.path,d.uses,c.was_image FROM changed c CROSS JOIN graph_image_paths d
            WHERE d.part=?1 AND d.path=c.path"
    } else {
        "SELECT path,uses,0 FROM graph_image_paths WHERE part=?1"
    };
    let mut stmt = db.prepare_cached(sql)?;
    let mut rows = stmt.query([&base.hash])?;
    let mut unchanged = retained.map_or(0, |p| p.image_calls);
    let mut touched = 0;
    while let Some(row) = rows.next()? {
        let path = row.get_ref(0)?.as_str()?;
        let uses = usize::try_from(crate::pipeline::sql_u64(row, 1)?)?;
        if row.get::<_, bool>(2)? {
            unchanged = unchanged
                .checked_sub(uses)
                .ok_or("invalid image dependency count")?;
        }
        *checked += 1;
        if let Some(v) = paths.get(path)?.filter(|v| v.size <= MAX_IMAGE) {
            observe_pixels(db, indexer, &v)?;
            touched += uses;
            indexer.reused += uses - 1;
        }
    }
    indexer.reused += unchanged;
    Ok(DatasetPart {
        base,
        image_calls: unchanged + touched,
    })
}

pub(super) fn index(
    pipeline: &Pipeline,
    id: i64,
    root: &str,
    rebuild: bool,
    db: &Connection,
) -> Result<IndexReport> {
    db.execute_batch(SCHEMA)?;
    let mut indexer = Indexer {
        pipeline,
        db: Some(db),
        rebuild,
        reused: 0,
        extracted: 0,
    };
    let mut changes = 0;
    let mut checked = 0;
    let existing = if rebuild {
        None
    } else {
        descriptor(db, root, false)?
    };
    let desc = if let Some(desc) = existing {
        indexer.reused = desc.discovery.part.calls
            + desc.interop.calls
            + desc
                .datasets
                .values()
                .map(|p| p.base.calls + p.image_calls)
                .sum::<usize>();
        desc
    } else {
        let (prior, n) = advance(pipeline, db, id, root, rebuild)?;
        changes = n;
        let paths = PathIndex(db);
        let (config, configured) = paths.config(&indexer)?;
        let (discovery, interop, prior_datasets) = match prior {
            Some(d) => (Some(d.discovery), Some(d.interop), d.datasets),
            None => (None, None, BTreeMap::new()),
        };
        let discovery = discover_part(
            &mut indexer,
            &paths,
            &configured,
            config.status == SourceStatus::Missing,
            discovery,
        )?;
        let interop = interop_part(&mut indexer, &paths, interop)?;
        let mut datasets = BTreeMap::new();
        let mut remaining = MAX_COCO_PER_SNAPSHOT;
        for (ds, inferred) in configured
            .iter()
            .map(|c| (c, false))
            .chain(discovery.inferred.iter().map(|c| (c, true)))
        {
            let allowed =
                inferred || allow_coco(paths.get(&ds.annotations)?.as_ref(), &mut remaining);
            let part = dataset_part(
                &mut indexer,
                &paths,
                ds,
                allowed,
                inferred,
                prior_datasets.get(&ds.id),
                &mut checked,
            )?;
            datasets.insert(ds.id.clone(), part);
        }
        let desc = Descriptor {
            config,
            discovery,
            interop,
            datasets,
        };
        db.execute(
            "INSERT OR REPLACE INTO graph_versions VALUES(?1,?2,?3)",
            params![root, DESCRIPTOR_EXTRACTOR, store(db, &desc)?],
        )?;
        desc
    };
    db.execute(
        "INSERT OR REPLACE INTO graph_pins VALUES(?1,?2)",
        params![id, root],
    )?;
    if super::datasets::start(db, id, rebuild)? {
        super::datasets::coco_entries(db, id, desc.datasets.keys())?;
        super::dataset_metadata::index(pipeline, db, id)?;
        super::datasets::finish(db, id)?;
    }
    Ok(IndexReport {
        schema_version: 1,
        snapshot: id,
        extractor: EXTRACTOR,
        config_status: desc.config.status,
        datasets: desc.datasets.len(),
        extracted: indexer.extracted,
        reused: indexer.reused,
        manifest_changes: Some(changes),
        image_paths_checked: Some(checked),
    })
}

pub(super) fn load(
    pipeline: &Pipeline,
    db: &Connection,
    id: i64,
    root: &str,
    scope: Scope<'_>,
) -> Result<Option<Graph>> {
    let Some(desc) = pinned(db, id, root)? else {
        return Ok(None);
    };
    let mut datasets = BTreeMap::new();
    let mut manifest = pipeline.manifest_lookup(root);
    let mut cached =
        db.prepare_cached("SELECT part FROM graph_pixels WHERE extractor=?1 AND digest=?2")?;
    for (name, p) in desc.datasets {
        if !scope.includes(&name) {
            continue;
        }
        let mut ds: Dataset = part(db, &p.base.hash)?;
        for image in ds.images.values_mut() {
            let v = manifest.get(&image.path)?;
            image.pixels = match v.filter(|v| v.size <= MAX_IMAGE) {
                Some(v) => part(
                    db,
                    &cached
                        .query_row(params![COCO_EXTRACTOR, v.digest], |r| r.get::<_, String>(0))?,
                )?,
                None => None,
            };
            image.file = image_source(&image.path, v, &image.pixels);
        }
        datasets.insert(name, ds);
    }
    Ok(Some(Graph {
        config: desc.config,
        discovery: if matches!(scope, Scope::Interop) {
            discovery::Report::default()
        } else {
            part(db, &desc.discovery.part.hash)?
        },
        interoperability: if matches!(scope, Scope::Dataset(_)) {
            None
        } else {
            Some(part(db, &desc.interop.hash)?)
        },
        datasets,
    }))
}

pub(super) fn discovery(
    db: &Connection,
    id: i64,
    root: &str,
) -> Result<Option<(SourceStatus, discovery::Report)>> {
    pinned(db, id, root)?
        .map(|d| Ok((d.config.status, part(db, &d.discovery.part.hash)?)))
        .transpose()
}

pub(super) fn cold_discovery(
    pipeline: &Pipeline,
    id: i64,
) -> Result<(SourceStatus, discovery::Report)> {
    let mut db = Connection::open("")?;
    db.pragma_update(None, "cache_size", -512)?;
    let tx = db.transaction()?;
    tx.execute_batch(SCHEMA)?;
    let paths = PathIndex(&tx);
    pipeline.visit_manifest(id, |path, v| paths.write(path, v))?;
    let mut indexer = Indexer {
        pipeline,
        db: None,
        reused: 0,
        extracted: 0,
        rebuild: false,
    };
    let (config, configured) = paths.config(&indexer)?;
    let (report, _) = discovery::scan(
        &mut indexer,
        &paths.candidates(&configured)?,
        &paths,
        &configured,
        config.status == SourceStatus::Missing,
        |_, _| {},
    )?;
    Ok((config.status, report))
}
