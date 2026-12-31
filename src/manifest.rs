//! Format 3 page bytes are compact serde JSON with the field order below.
//! The digest includes a format tag so future encodings can use a new namespace.
use crate::{pipeline::Version, tree, Result};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::cmp::Ordering;

pub const FORMAT: i64 = 3;
pub const SCHEMA: &str = "
    CREATE TABLE manifest_pages(hash TEXT PRIMARY KEY NOT NULL, body BLOB NOT NULL);
    CREATE TABLE manifest_roots(snapshot INTEGER PRIMARY KEY REFERENCES snapshots(id),
                                hash TEXT NOT NULL REFERENCES manifest_pages(hash));";
pub const STAGING: &str =
    "CREATE TEMP TABLE observed(path TEXT PRIMARY KEY, object INTEGER NOT NULL,
    size INTEGER NOT NULL, executable INTEGER NOT NULL) WITHOUT ROWID";

const FANOUT: usize = 16;
// 65 path components of 255 bytes, worst-case JSON escaping, two bounds per child.
const MAX_PAGE_BYTES: usize = 4 << 20;
type Entry = (String, Version);

#[derive(Serialize, Deserialize)]
enum Page {
    Files(Vec<Entry>),
    Children(Vec<Link>),
}

#[derive(Serialize, Deserialize, PartialEq)]
struct Link {
    first: String,
    last: String,
    hash: String,
}

fn digest(bytes: &[u8]) -> String {
    hex::encode(
        Sha256::new()
            .chain_update(b"onedp-manifest-v1\0")
            .chain_update(bytes)
            .finalize(),
    )
}

fn save(db: &Connection, page: &Page) -> Result<String> {
    let bytes = serde_json::to_vec(page)?;
    if bytes.len() > MAX_PAGE_BYTES {
        return Err("manifest page exceeds storage limit".into());
    }
    let hash = digest(&bytes);
    let inserted = db
        .prepare_cached("INSERT INTO manifest_pages VALUES(?1,?2) ON CONFLICT(hash) DO NOTHING")?
        .execute(params![hash, bytes])?;
    if inserted == 0 {
        let matches: bool = db
            .prepare_cached("SELECT body=?2 FROM manifest_pages WHERE hash=?1")?
            .query_row(params![hash, bytes], |r| r.get(0))?;
        if !matches {
            return Err("existing manifest page failed verification".into());
        }
    }
    Ok(hash)
}

// Anchors depend only on paths. A content or mode edit preserves grouping.
// Min/max fanout bounds the stack and prevents a run without anchors growing a page.
fn cut(level: usize, len: usize, last: &str) -> bool {
    if len < 4 || len == FANOUT {
        return len == FANOUT;
    }
    let anchor = Sha256::new()
        .chain_update((level as u64).to_be_bytes())
        .chain_update(last.as_bytes())
        .finalize();
    anchor[0] & 7 == 0
}

fn leaf(db: &Connection, entries: Vec<Entry>) -> Result<Link> {
    let first = entries.first().unwrap().0.clone();
    let last = entries.last().unwrap().0.clone();
    Ok(Link {
        first,
        last,
        hash: save(db, &Page::Files(entries))?,
    })
}

fn branch(db: &Connection, children: Vec<Link>) -> Result<Link> {
    let first = children.first().unwrap().first.clone();
    let last = children.last().unwrap().last.clone();
    Ok(Link {
        first,
        last,
        hash: save(db, &Page::Children(children))?,
    })
}

fn push(
    db: &Connection,
    levels: &mut Vec<Vec<Link>>,
    mut level: usize,
    mut link: Link,
) -> Result<()> {
    loop {
        if level == levels.len() {
            levels.push(Vec::new());
        }
        let flush = cut(level + 1, levels[level].len() + 1, &link.last);
        levels[level].push(link);
        if !flush {
            return Ok(());
        }
        link = branch(db, std::mem::take(&mut levels[level]))?;
        level += 1;
    }
}

pub fn publish(db: &Connection, snapshot: i64) -> Result<()> {
    let mut levels = Vec::new();
    let mut entries = Vec::new();
    let mut stmt = db.prepare(
        "SELECT f.path,o.digest,f.size,f.executable
        FROM temp.observed f LEFT JOIN objects o ON o.id=f.object ORDER BY f.path",
    )?;
    for item in stmt.query_map([], crate::pipeline::entry)? {
        let entry = item?;
        let flush = cut(0, entries.len() + 1, &entry.0);
        entries.push(entry);
        if flush {
            push(db, &mut levels, 0, leaf(db, std::mem::take(&mut entries))?)?;
        }
    }
    if !entries.is_empty() {
        push(db, &mut levels, 0, leaf(db, entries)?)?;
    }
    let mut root = None;
    for mut children in levels {
        if let Some(link) = root.take() {
            children.push(link);
        }
        root = match children.len() {
            0 => None,
            1 => children.pop(),
            _ => Some(branch(db, children)?),
        };
    }
    let hash = match root {
        Some(link) => link.hash,
        None => save(db, &Page::Files(Vec::new()))?,
    };
    db.execute(
        "INSERT INTO manifest_roots VALUES(?1,?2)",
        params![snapshot, hash],
    )?;
    Ok(())
}

pub(crate) fn root(db: &Connection, id: i64) -> Result<String> {
    Ok(db.query_row(
        "SELECT hash FROM manifest_roots WHERE snapshot=?1",
        [id],
        |r| r.get(0),
    )?)
}

fn load(db: &Connection, hash: &str) -> Result<Page> {
    let mut statement =
        db.prepare_cached("SELECT body FROM manifest_pages WHERE hash=?1 AND length(body)<=?2")?;
    let mut rows = statement.query(params![hash, i64::try_from(MAX_PAGE_BYTES)?])?;
    let row = rows.next()?.ok_or("missing or oversized manifest page")?;
    let bytes = row.get_ref(0)?.as_blob()?;
    if digest(bytes) != hash {
        return Err("manifest page failed verification".into());
    }
    let page: Page = serde_json::from_slice(bytes)?;
    let valid = match &page {
        Page::Files(v) => {
            v.len() <= FANOUT
                && v.iter().all(|(p, _)| tree::valid_path(p))
                && v.windows(2).all(|w| w[0].0 < w[1].0)
        }
        Page::Children(v) => {
            (1..=FANOUT).contains(&v.len())
                && v.iter().all(|l| l.first <= l.last)
                && v.windows(2).all(|w| w[0].last < w[1].first)
        }
    };
    if !valid {
        return Err("invalid manifest page".into());
    }
    Ok(page)
}

enum Item {
    Page(Link, u8),
    File(Entry),
}
impl Item {
    fn first(&self) -> &str {
        match self {
            Self::Page(l, _) => &l.first,
            Self::File((p, _)) => p,
        }
    }
    fn last(&self) -> &str {
        match self {
            Self::Page(l, _) => &l.last,
            Self::File((p, _)) => p,
        }
    }
}

#[derive(Clone, Copy)]
enum Range<'a> {
    After(Option<&'a str>),
    Leaf(&'a str),
}
impl Range<'_> {
    fn includes(self, item: &Item) -> bool {
        match self {
            Range::After(after) => after.is_none_or(|p| item.last() > p),
            Range::Leaf(p) => {
                matches!(item, Item::File(_)) || (item.first() <= p && p <= item.last())
            }
        }
    }
}

pub(crate) struct Cursor<'a> {
    db: &'a Connection,
    pending: Vec<Item>,
    range: Range<'a>,
}
impl<'a> Cursor<'a> {
    fn new(db: &'a Connection, hash: &str, range: Range<'a>) -> Result<Self> {
        let mut cursor = Self {
            db,
            pending: Vec::new(),
            range,
        };
        cursor.extend(load(db, hash)?, 0)?;
        Ok(cursor)
    }
    pub fn after(db: &'a Connection, id: i64, after: Option<&'a str>) -> Result<Self> {
        Self::new(db, &root(db, id)?, Range::After(after))
    }
    fn extend(&mut self, page: Page, depth: u8) -> Result<()> {
        // Four children per ordinary internal page put even a u64-sized
        // manifest within 32 levels. Bound the frontier for corrupt catalogs.
        if depth > 32 {
            return Err("manifest tree exceeds depth limit".into());
        }
        let range = self.range;
        match page {
            Page::Children(v) => self.pending.extend(
                v.into_iter()
                    .rev()
                    .map(|l| Item::Page(l, depth + 1))
                    .filter(|i| range.includes(i)),
            ),
            Page::Files(v) => self.pending.extend(
                v.into_iter()
                    .rev()
                    .map(Item::File)
                    .filter(|i| range.includes(i)),
            ),
        }
        Ok(())
    }
    fn expand(&mut self) -> Result<()> {
        let Some(Item::Page(l, depth)) = self.pending.pop() else {
            unreachable!()
        };
        let page = load(self.db, &l.hash)?;
        let bounds = match &page {
            Page::Files(v) => v.first().zip(v.last()).map(|(a, b)| (&a.0, &b.0)),
            Page::Children(v) => v.first().zip(v.last()).map(|(a, b)| (&a.first, &b.last)),
        };
        if bounds != Some((&l.first, &l.last)) {
            return Err("invalid manifest page bounds".into());
        }
        self.extend(page, depth)
    }
    fn file(&mut self) -> Entry {
        let Some(Item::File(entry)) = self.pending.pop() else {
            unreachable!()
        };
        entry
    }
}

impl Iterator for Cursor<'_> {
    type Item = Result<Entry>;
    fn next(&mut self) -> Option<Self::Item> {
        loop {
            match self.pending.last()? {
                Item::File(_) => return Some(Ok(self.file())),
                Item::Page(_, _) => {
                    if let Err(e) = self.expand() {
                        self.pending.clear();
                        return Some(Err(e));
                    }
                }
            }
        }
    }
}

/// Repeated lookups share at most one verified leaf (up to 16 entries).
pub(crate) struct Lookup<'a> {
    db: &'a Connection,
    root: &'a str,
    leaf: Vec<Entry>,
}

impl<'a> Lookup<'a> {
    pub fn new(db: &'a Connection, root: &'a str) -> Self {
        Self {
            db,
            root,
            leaf: Vec::new(),
        }
    }

    pub fn get(&mut self, path: &str) -> Result<Option<&Version>> {
        let covered = self
            .leaf
            .first()
            .zip(self.leaf.last())
            .is_some_and(|(first, last)| first.0.as_str() <= path && path <= last.0.as_str());
        if !covered {
            self.leaf =
                Cursor::new(self.db, self.root, Range::Leaf(path))?.collect::<Result<_>>()?;
        }
        Ok(self
            .leaf
            .binary_search_by(|(p, _)| p.as_str().cmp(path))
            .ok()
            .map(|i| &self.leaf[i].1))
    }
}

pub fn lookup(db: &Connection, id: i64, path: &str) -> Result<Option<Version>> {
    Ok(Lookup::new(db, &root(db, id)?).get(path)?.cloned())
}

pub fn diff(
    db: &Connection,
    old: i64,
    new: i64,
    after: &str,
    limit: Option<u32>,
    mut emit: impl FnMut(&str, Option<&Version>, Option<&Version>) -> Result<()>,
) -> Result<u64> {
    let (a, b) = (root(db, old)?, root(db, new)?);
    if a == b {
        return Ok(0);
    }
    let mut a = Cursor::new(db, &a, Range::After(Some(after)))?;
    let mut b = Cursor::new(db, &b, Range::After(Some(after)))?;
    let mut count = 0;
    while limit.is_none_or(|n| count < u64::from(n)) {
        let (x, y) = (a.pending.last(), b.pending.last());
        if let (Some(Item::Page(x, _)), Some(Item::Page(y, _))) = (x, y) {
            if x == y {
                a.pending.pop();
                b.pending.pop();
                continue;
            }
        }
        let order = match (x, y) {
            (Some(x), Some(y)) => x.first().cmp(y.first()),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => break,
        };
        // Expand the enclosing range first, keeping smaller subtrees available
        // for hash comparison even when the two snapshots have different heights.
        if let Some(Item::Page(x, _)) = x {
            if order.is_lt()
                || (order.is_eq() && !matches!(y,Some(Item::Page(y,_)) if y.last > x.last))
            {
                a.expand()?;
                continue;
            }
        }
        if matches!(y, Some(Item::Page(_, _))) && !order.is_lt() {
            b.expand()?;
            continue;
        }
        match order {
            Ordering::Less => {
                let (p, v) = a.file();
                emit(&p, Some(&v), None)?;
            }
            Ordering::Greater => {
                let (p, v) = b.file();
                emit(&p, None, Some(&v))?;
            }
            Ordering::Equal => {
                let (p, old) = a.file();
                let (_, new) = b.file();
                if old == new {
                    continue;
                }
                emit(&p, Some(&old), Some(&new))?;
            }
        }
        count += 1;
    }
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{BTreeMap, BTreeSet};

    #[test]
    fn diff_matches_ordered_merge_across_tree_heights_and_cursors() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE snapshots(id INTEGER PRIMARY KEY);
            CREATE TABLE objects(id INTEGER PRIMARY KEY, digest TEXT NOT NULL)",
        )
        .unwrap();
        db.execute_batch(SCHEMA).unwrap();
        db.execute_batch(STAGING).unwrap();
        let mut history = Vec::new();
        for (index, count) in [0, 15, 1340, 300, 16].into_iter().enumerate() {
            let id = index as i64 + 1;
            let mut files = BTreeMap::new();
            db.execute("INSERT INTO snapshots VALUES(?1)", [id])
                .unwrap();
            db.execute("DELETE FROM observed", []).unwrap();
            for i in 0..count {
                let path = format!("p{:04}", (i * 421 + index) % 1501);
                let version = Version {
                    digest: hex::encode(Sha256::digest(path.as_bytes())),
                    size: path.len() as u64,
                    executable: i % 3 == 0,
                };
                db.execute("INSERT INTO objects(digest) VALUES(?1)", [&version.digest])
                    .unwrap();
                db.execute(
                    "INSERT INTO observed VALUES(?1,?2,?3,?4)",
                    params![
                        path,
                        db.last_insert_rowid(),
                        i64::try_from(version.size).unwrap(),
                        version.executable
                    ],
                )
                .unwrap();
                files.insert(path, version);
            }
            publish(&db, id).unwrap();
            history.push(files);
        }
        for (i, a) in history.iter().enumerate() {
            for (j, b) in history.iter().enumerate() {
                let all: BTreeSet<_> = a.keys().chain(b.keys()).collect();
                for (after, limit) in [
                    ("", None),
                    ("p0000", Some(1)),
                    ("p0822a", Some(17)),
                    ("z", Some(3)),
                ] {
                    let expected = all
                        .iter()
                        .copied()
                        .filter(|p| p.as_str() > after && a.get(*p) != b.get(*p))
                        .take(limit.map_or(usize::MAX, |n| n as usize))
                        .map(|p| (p.clone(), a.get(p).cloned(), b.get(p).cloned()))
                        .collect::<Vec<_>>();
                    let mut actual = Vec::new();
                    let count = diff(
                        &db,
                        i as i64 + 1,
                        j as i64 + 1,
                        after,
                        limit,
                        |p, old, new| {
                            actual.push((p.to_owned(), old.cloned(), new.cloned()));
                            Ok(())
                        },
                    )
                    .unwrap();
                    assert_eq!(count as usize, expected.len());
                    assert!(actual == expected, "snapshots {i} and {j}, cursor {after}");
                }
            }
        }
    }
}
