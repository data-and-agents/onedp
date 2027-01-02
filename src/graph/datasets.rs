use super::coco;
use crate::Result;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};

const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS dataset_graph_v1_snapshots(snapshot INTEGER PRIMARY KEY);
    CREATE TABLE IF NOT EXISTS dataset_graph_v1_metadata_snapshots(snapshot INTEGER PRIMARY KEY);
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
        "SELECT EXISTS(SELECT 1 FROM dataset_graph_v1_metadata_snapshots WHERE snapshot=?1)",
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
    db.execute(
        "INSERT OR IGNORE INTO dataset_graph_v1_metadata_snapshots VALUES (?1)",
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
    let scope = (!exact).then_some(snapshot);
    let version = coco::digest(&serde_json::to_vec(&(id, scope, &content))?);
    db.execute(
        "INSERT OR IGNORE INTO dataset_graph_v1_versions VALUES (?1,?2)",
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

fn table_exists(db: &Connection, name: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?1)",
        [name],
        |row| row.get(0),
    )?)
}

fn indexed(db: &Connection, snapshot: i64) -> Result<()> {
    if table_exists(db, "dataset_graph_v1_snapshots")?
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

fn value((id, version, content, observation): Entry) -> Result<Value> {
    Ok(json!({
        "id": id, "version": version,
        "content": serde_json::from_str::<Value>(&content)?,
        "observation": serde_json::from_str::<Value>(&observation)?,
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
    .map(value)
    .transpose()
}

pub(super) fn query(
    db: &Connection,
    snapshot: i64,
    id: Option<&str>,
    from: Option<i64>,
    after: Option<&str>,
    limit: u32,
) -> Result<Value> {
    indexed(db, snapshot)?;
    if let Some(id) = id {
        let current = get(db, snapshot, id)?;
        let baseline = from
            .map(|before| {
                indexed(db, before)?;
                get(db, before, id)
            })
            .transpose()?
            .flatten();
        let same_version = baseline.as_ref().zip(current.as_ref()).and_then(|(a, b)| {
            (a["observation"]["version_exact"] == true && b["observation"]["version_exact"] == true)
                .then(|| a["version"] == b["version"])
        });
        return Ok(json!({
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
    let sources = if table_exists(db, "dataset_graph_v1_sources")? {
        let mut stmt = db.prepare(
            "SELECT path,status FROM dataset_graph_v1_sources WHERE snapshot=?1 ORDER BY path",
        )?;
        let rows = stmt.query_map([snapshot], |row| {
            Ok(json!({"path": row.get::<_, String>(0)?, "status": row.get::<_, String>(1)?}))
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    } else {
        Vec::new()
    };
    let next_after = truncated.then(|| &items[items.len() - 1]["id"]);
    Ok(
        json!({"snapshot": snapshot, "items": items, "truncated": truncated, "next_after": next_after, "sources": sources}),
    )
}
