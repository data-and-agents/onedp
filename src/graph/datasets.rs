use super::{coco, load, Scope};
use crate::{pipeline::Pipeline, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};

const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS dataset_graph_v1_snapshots(snapshot INTEGER PRIMARY KEY);
    CREATE TABLE IF NOT EXISTS dataset_graph_v1_stamps(
        snapshot INTEGER NOT NULL, id TEXT NOT NULL, version TEXT NOT NULL,
        observation TEXT NOT NULL, PRIMARY KEY(snapshot,id)
    ) WITHOUT ROWID;
    CREATE TABLE IF NOT EXISTS dataset_graph_v1_sources(
        snapshot INTEGER NOT NULL, path TEXT NOT NULL, status TEXT NOT NULL,
        PRIMARY KEY(snapshot,path)
    ) WITHOUT ROWID;
    CREATE TABLE IF NOT EXISTS dataset_partition_v1_parts(
        part INTEGER PRIMARY KEY, reuse_key TEXT NOT NULL UNIQUE, evidence TEXT NOT NULL
    );
    CREATE TABLE IF NOT EXISTS dataset_graph_v1_versions(
        version TEXT PRIMARY KEY, content TEXT NOT NULL
    ) WITHOUT ROWID;
";

pub(super) fn start(db: &Connection, snapshot: i64, rebuild: bool) -> Result<bool> {
    db.execute_batch(SCHEMA)?;
    let indexed = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM dataset_graph_v1_snapshots WHERE snapshot=?1)",
        [snapshot],
        |row| row.get::<_, bool>(0),
    )?;
    if indexed && !rebuild {
        return Ok(false);
    }
    db.execute(
        "DELETE FROM dataset_graph_v1_stamps WHERE snapshot=?1",
        [snapshot],
    )?;
    db.execute(
        "DELETE FROM dataset_graph_v1_sources WHERE snapshot=?1",
        [snapshot],
    )?;
    Ok(true)
}

pub(super) fn source_status(
    db: &Connection,
    snapshot: i64,
    path: &str,
    status: &str,
) -> Result<()> {
    db.execute(
        "INSERT OR REPLACE INTO dataset_graph_v1_sources VALUES (?1,?2,?3)",
        params![snapshot, path, status],
    )?;
    Ok(())
}

pub(super) fn finish(db: &Connection, snapshot: i64) -> Result<()> {
    db.execute(
        "INSERT OR IGNORE INTO dataset_graph_v1_snapshots VALUES (?1)",
        [snapshot],
    )?;
    Ok(())
}

fn partition_key(id: &str, source: &Value, snapshot: i64, part: &Value) -> Result<String> {
    let scope = (part["strength"] != "exact").then_some(snapshot);
    Ok(coco::digest(&serde_json::to_vec(&(
        "dataset-part/v1",
        id,
        source,
        scope,
        part,
    ))?))
}

fn version_id(id: &str, snapshot: i64, exact: bool, content: &Value) -> Result<String> {
    let scope = (!exact).then_some(snapshot);
    Ok(coco::digest(&serde_json::to_vec(&(id, scope, content))?))
}

pub(super) fn put(
    db: &Connection,
    snapshot: i64,
    id: &str,
    mut content: Value,
    exact: bool,
    observation: Value,
) -> Result<()> {
    let version = version_id(id, snapshot, exact, &content)?;
    if let Some(parts) = content
        .as_object_mut()
        .and_then(|obj| obj.remove("partitions"))
    {
        let mut manifest = Vec::new();
        let mut lookup = db.prepare_cached(
            "SELECT part FROM dataset_partition_v1_parts WHERE reuse_key=?1 AND evidence=?2",
        )?;
        let mut save = db.prepare_cached(
            "INSERT INTO dataset_partition_v1_parts(reuse_key,evidence) VALUES (?1,?2)
             ON CONFLICT(reuse_key) DO UPDATE SET evidence=excluded.evidence RETURNING part",
        )?;
        for part in parts.as_array().ok_or("invalid partition manifest")? {
            let key = partition_key(id, &content["source"], snapshot, part)?;
            let evidence = part.to_string();
            let values = params![key, evidence];
            let reference = match lookup
                .query_row(values, |row| row.get::<_, i64>(0))
                .optional()?
            {
                Some(reference) => reference,
                None => save.query_row(values, |row| row.get(0))?,
            };
            manifest.push(reference);
        }
        content["part_manifest_v1"] = json!(manifest);
    }
    db.execute(
        "INSERT INTO dataset_graph_v1_versions VALUES (?1,?2)
         ON CONFLICT(version) DO UPDATE SET content=excluded.content WHERE content<>excluded.content",
        params![version, content.to_string()],
    )?;
    db.execute(
        "INSERT INTO dataset_graph_v1_stamps VALUES (?1,?2,?3,?4)",
        params![snapshot, id, version, observation.to_string()],
    )?;
    Ok(())
}

pub(super) fn coco_entries<'a>(
    db: &Connection,
    snapshot: i64,
    names: impl IntoIterator<Item = &'a String>,
) -> Result<()> {
    for name in names {
        put(
            db,
            snapshot,
            &format!("coco:{name}"),
            json!({"kind": "coco", "namespace": "coco", "name": name}),
            false,
            json!({"legacy_dataset": name, "coverage": "unknown"}),
        )?;
    }
    Ok(())
}

fn indexed(db: &Connection, snapshot: i64) -> Result<()> {
    let exists = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='dataset_graph_v1_snapshots')",
        [],
        |row| row.get::<_, bool>(0),
    )?;
    if exists
        && db.query_row(
            "SELECT EXISTS(SELECT 1 FROM dataset_graph_v1_snapshots WHERE snapshot=?1)",
            [snapshot],
            |row| row.get::<_, bool>(0),
        )?
    {
        return Ok(());
    }
    Err(
        format!("snapshot {snapshot} has no dataset projection; run onedp graph index {snapshot}")
            .into(),
    )
}

type Entry = (String, String, Option<String>, String);

fn hydrate(db: &Connection, id: &str, snapshot: i64, content: &mut Value) -> Result<()> {
    let Some(manifest) = content
        .as_object_mut()
        .and_then(|obj| obj.remove("part_manifest_v1"))
    else {
        return Ok(());
    };
    if content.get("partitions").is_some() {
        return Err("conflicting stored partition representations".into());
    }
    let mut lookup = db.prepare_cached(
        "SELECT reuse_key,evidence FROM dataset_partition_v1_parts WHERE part=?1",
    )?;
    let mut partitions = Vec::new();
    for reference in manifest
        .as_array()
        .ok_or("invalid stored partition manifest")?
    {
        let (key, evidence): (String, String) = lookup.query_row(
            [reference
                .as_i64()
                .ok_or("invalid stored partition reference")?],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let evidence: Value = serde_json::from_str(&evidence)?;
        if key != partition_key(id, &content["source"], snapshot, &evidence)? {
            return Err("partition evidence does not match its scoped key".into());
        }
        partitions.push(evidence);
    }
    content["partitions"] = Value::Array(partitions);
    Ok(())
}

fn value(
    db: &Connection,
    snapshot: i64,
    (id, version, content, observation): Entry,
) -> Result<Value> {
    let mut content: Value =
        serde_json::from_str(content.as_deref().ok_or("missing stored version")?)?;
    let observation: Value = serde_json::from_str(&observation)?;
    hydrate(db, &id, snapshot, &mut content)?;
    if version_id(
        &id,
        snapshot,
        observation["version_exact"] == true,
        &content,
    )? != version
    {
        return Err("dataset version content does not match its ID".into());
    }
    Ok(json!({
        "id": id, "version": version,
        "content": content,
        "observation": observation,
    }))
}

fn entry(row: &rusqlite::Row<'_>) -> rusqlite::Result<Entry> {
    Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
}

fn get(db: &Connection, snapshot: i64, id: &str) -> Result<Option<Value>> {
    db.query_row(
        "SELECT s.id,s.version,v.content,s.observation FROM dataset_graph_v1_stamps s
         LEFT JOIN dataset_graph_v1_versions v USING(version) WHERE s.snapshot=?1 AND s.id=?2",
        params![snapshot, id],
        entry,
    )
    .optional()
    .map_err(Into::into)
    .and_then(|row| row.map(|item| value(db, snapshot, item)).transpose())
    .map_err(|error| format!("dataset evidence incomplete for {id} at snapshot {snapshot}: {error}; run onedp graph index {snapshot} --rebuild").into())
}

fn compare_partitions(before: &Value, after: &Value) -> Option<Value> {
    let old = before["content"]["partitions"].as_array()?;
    let new = after["content"]["partitions"].as_array()?;
    if before["content"]["source"] != after["content"]["source"] {
        return Some(json!({"status": "different_source"}));
    }
    let complete_before = before["observation"]["coverage"] == "complete";
    let complete_after = after["observation"]["coverage"] == "complete";
    let mut changes = Vec::new();
    let (mut left, mut right) = (old.iter().peekable(), new.iter().peekable());
    while left.peek().is_some() || right.peek().is_some() {
        let old_id = left.peek().and_then(|p| p["id"].as_str());
        let new_id = right.peek().and_then(|p| p["id"].as_str());
        let (id, status) = match (old_id, new_id) {
            (Some(id), Some(other)) if id == other => {
                let (a, b) = (left.next()?, right.next()?);
                let status = if a["strength"] != "exact" || b["strength"] != "exact" {
                    "unknown"
                } else if a["token"] == b["token"] {
                    "unchanged"
                } else {
                    "changed"
                };
                (id, status)
            }
            (Some(id), other) if other.is_none_or(|b| id < b) => {
                left.next();
                (id, if complete_after { "removed" } else { "unknown" })
            }
            (_, Some(id)) => {
                right.next();
                (id, if complete_before { "added" } else { "unknown" })
            }
            _ => return None,
        };
        changes.push(json!({"id":id, "status":status}));
    }
    Some(
        json!({"status":"compared", "complete_inventory": complete_before && complete_after,
            "row_comparison": "unavailable", "incremental_metric": null, "items": changes}),
    )
}

fn compare_metrics(before: &Value, after: &Value) -> Vec<Value> {
    let old = before["observation"]["metrics"].as_array();
    let new = after["observation"]["metrics"].as_array();
    new.into_iter().flatten().map(|current| {
        let prior = old.into_iter().flatten().find(|metric| metric["name"] == current["name"]);
        let delta = prior
            .filter(|prior| {
                prior["unit"] == current["unit"] && prior["definition"] == current["definition"]
                    && prior["coverage"] == "complete" && current["coverage"] == "complete"
            })
            .and_then(|prior| current["value"].as_f64().zip(prior["value"].as_f64()))
            .map(|(current, prior)| current - prior)
            .filter(|delta| delta.is_finite());
        json!({"name": current["name"], "unit": current["unit"], "definition": current["definition"],
            "baseline": prior, "current": current, "delta": delta})
    }).collect()
}

fn mark_stale_metrics(pipeline: &Pipeline, before: i64, observation: &mut Value) -> Result<()> {
    for metric in observation["metrics"].as_array_mut().into_iter().flatten() {
        let Some((path, digest)) = metric["path"]
            .as_str()
            .zip(metric["version"]["digest"].as_str())
        else {
            continue;
        };
        if metric["coverage"] == "complete"
            && pipeline
                .saved_version(before, path)?
                .is_some_and(|prior| prior.digest == digest)
        {
            metric["saved_value"] = metric["value"].take();
            metric["coverage"] = json!("unknown");
            metric["freshness"] = json!("stale");
            metric["unknown_reason"] = json!("unchanged_after_failed_data_change");
        }
    }
    Ok(())
}

fn inspected(
    pipeline: &Pipeline,
    db: &Connection,
    snapshot: i64,
    id: &str,
) -> Result<Option<Value>> {
    let Some(mut value) = get(db, snapshot, id)? else {
        return Ok(None);
    };
    let producer = &value["observation"]["producer"];
    let producer_link = match producer["kind"].as_str() {
        Some("dbt") => {
            let graph = load(pipeline, db, snapshot, Scope::Interop)?;
            let target = match (
                graph.interoperability.as_ref(),
                producer["manifest"].as_str(),
                producer["unique_id"].as_str(),
            ) {
                (Some(interop), Some(manifest), Some(resource)) => {
                    interop.scoped_dbt_resource(pipeline, snapshot, manifest, resource)?
                }
                _ => None,
            };
            json!({"relation": "declared_producer", "from": id, "to": target,
                "source": producer, "status": if target.is_some() { "observed" } else { "unresolved" }})
        }
        Some("declared") => json!({"relation": "declared_producer", "from": id,
            "to": producer["id"], "status": "declared"}),
        _ => Value::Null,
    };
    let observation = &value["observation"];
    let path = observation["metadata_path"].as_str().or_else(|| {
        (value["content"]["source"]["kind"] == "file"
            && value["content"].get("file_version").is_some())
        .then(|| value["content"]["source"]["locator"].as_str())
        .flatten()
    });
    let execution = match (path, pipeline.record(snapshot)?.run) {
        (Some(path), Some(run)) => {
            let before = pipeline.saved_version(run.before, path)?;
            let after = pipeline.saved_version(snapshot, path)?;
            let change = match (&before, &after) {
                (_, None) => "missing",
                (Some(a), Some(b)) if a == b => "unchanged",
                _ => "changed",
            };
            let execution = json!({"relation": "recorded_execution_observation", "dataset_version": value["version"],
                "path": path, "before_snapshot": run.before, "after_snapshot": snapshot,
                "before_version": before, "after_version": after, "file_change": change,
                "exit_code": run.exit_code});
            if run.exit_code != 0
                && change == "changed"
                && value["content"]["source"]["kind"] == "file"
                && value["observation"]["metadata_path"].is_null()
            {
                mark_stale_metrics(pipeline, run.before, &mut value["observation"])?;
            }
            execution
        }
        _ => Value::Null,
    };
    value["producer_link"] = producer_link;
    value["recorded_execution"] = execution;
    Ok(Some(value))
}

pub(super) fn query(
    pipeline: &Pipeline,
    db: &Connection,
    snapshot: i64,
    id: Option<&str>,
    from: Option<i64>,
    after: Option<&str>,
    limit: u32,
) -> Result<Value> {
    indexed(db, snapshot)?;
    if let Some(id) = id {
        let current = inspected(pipeline, db, snapshot, id)?;
        let baseline = from
            .map(|before| {
                indexed(db, before)?;
                inspected(pipeline, db, before, id)
            })
            .transpose()?
            .flatten();
        let same_version = baseline.as_ref().zip(current.as_ref()).and_then(|(a, b)| {
            (a["observation"]["version_exact"] == true && b["observation"]["version_exact"] == true)
                .then(|| a["version"] == b["version"])
        });
        let metrics = baseline
            .as_ref()
            .zip(current.as_ref())
            .map(|(before, after)| compare_metrics(before, after));
        return Ok(json!({
            "partition_comparison": baseline.as_ref().zip(current.as_ref()).and_then(|(a,b)| compare_partitions(a,b)),
            "metric_comparisons": metrics,
            "snapshot": snapshot, "from": from, "current": current,
            "baseline": baseline, "same_exact_version": same_version,
        }));
    }
    let mut stmt = db.prepare(
        "SELECT id,version FROM dataset_graph_v1_stamps
         WHERE snapshot=?1 AND id>?2 ORDER BY id LIMIT ?3",
    )?;
    let mut items = stmt
        .query_map(params![snapshot, after.unwrap_or(""), limit + 1], |row| {
            Ok(json!({"id": row.get::<_, String>(0)?, "version": row.get::<_, String>(1)?}))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let truncated = items.len() > limit as usize;
    items.truncate(limit as usize);
    let mut sources = db.prepare(
        "SELECT path,status FROM dataset_graph_v1_sources WHERE snapshot=?1 ORDER BY path",
    )?;
    let sources = sources
        .query_map([snapshot], |row| {
            Ok(json!({"path": row.get::<_, String>(0)?, "status": row.get::<_, String>(1)?}))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let next_after = truncated.then(|| &items[items.len() - 1]["id"]);
    Ok(
        json!({"snapshot": snapshot, "items": items, "truncated": truncated, "next_after": next_after, "sources": sources}),
    )
}
