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

pub(super) fn put(
    db: &Connection,
    snapshot: i64,
    id: &str,
    content: Value,
    exact: bool,
    observation: Value,
) -> Result<()> {
    let version = version_id(id, snapshot, exact, &content)?;
    db.execute(
        "INSERT INTO dataset_graph_v1_versions VALUES (?1,?2)
         ON CONFLICT(version) DO UPDATE SET content=excluded.content
         WHERE content<>excluded.content",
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

type Entry = (String, String, String, String);

fn version_id(id: &str, snapshot: i64, exact: bool, content: &Value) -> Result<String> {
    let scope = (!exact).then_some(snapshot);
    Ok(coco::digest(&serde_json::to_vec(&(id, scope, content))?))
}

fn value(snapshot: i64, (id, version, content, observation): Entry) -> Result<Value> {
    let content: Value = serde_json::from_str(&content)?;
    let observation: Value = serde_json::from_str(&observation)?;
    let exact = observation["version_exact"] == true;
    if version_id(&id, snapshot, exact, &content)? != version {
        return Err(format!("dataset version content does not match its ID; run onedp graph index {snapshot} --rebuild").into());
    }
    Ok(json!({
        "id": id, "version": version, "content": content, "observation": observation,
    }))
}

fn entry(row: &rusqlite::Row<'_>) -> rusqlite::Result<Entry> {
    Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
}

fn get(db: &Connection, snapshot: i64, id: &str) -> Result<Option<Value>> {
    db.query_row(
        "SELECT s.id,s.version,v.content,s.observation FROM dataset_graph_v1_stamps s
         JOIN dataset_graph_v1_versions v USING(version) WHERE s.snapshot=?1 AND s.id=?2",
        params![snapshot, id],
        entry,
    )
    .optional()?
    .map(|item| value(snapshot, item))
    .transpose()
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
        (value["content"]["source"]["kind"] == "file")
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
