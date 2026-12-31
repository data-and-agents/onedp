use super::{Coverage, Pixels};
use crate::Result;
use image::{ImageFormat, ImageReader, Limits};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, io::Cursor};

pub(super) fn digest(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Coco {
    pub images: Table<CocoImage>,
    pub categories: Table<String>,
    pub annotations: Table<CocoAnnotation>,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Table<T> {
    pub coverage: Coverage,
    pub rows: BTreeMap<i64, T>,
}

impl<T> Default for Table<T> {
    fn default() -> Self {
        Self {
            coverage: Coverage::Missing,
            rows: BTreeMap::new(),
        }
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct CocoImage {
    pub path: String,
    pub digest: String,
}

#[derive(Serialize, Deserialize)]
pub(super) struct CocoAnnotation {
    pub image: i64,
    pub category: i64,
    pub digest: String,
}

pub(super) fn extract(bytes: &[u8]) -> Result<Coco> {
    let root: Value = match serde_json::from_slice(bytes) {
        Ok(root) => root,
        Err(_) => return Ok(Coco::default()),
    };
    Ok(Coco {
        images: table(&root, "images", |row, digest| {
            let path = row.get("file_name")?.as_str()?;
            super::valid_evidence_path(path).then(|| CocoImage {
                path: path.to_owned(),
                digest,
            })
        }),
        categories: table(&root, "categories", |row, digest| {
            row.get("name")?.as_str()?;
            Some(digest)
        }),
        annotations: table(&root, "annotations", |row, digest| {
            Some(CocoAnnotation {
                image: row.get("image_id")?.as_i64()?,
                category: row.get("category_id")?.as_i64()?,
                digest,
            })
        }),
    })
}

fn table<T>(root: &Value, key: &str, row: impl Fn(&Value, String) -> Option<T>) -> Table<T> {
    let Some(items) = root.get(key).and_then(Value::as_array) else {
        return Table::default();
    };
    let mut table = Table {
        coverage: Coverage::Complete,
        rows: BTreeMap::new(),
    };
    let mut seen = std::collections::BTreeSet::new();
    for item in items {
        let Some(id) = item.get("id").and_then(Value::as_i64) else {
            table.coverage = Coverage::Partial;
            continue;
        };
        if !seen.insert(id) {
            table.rows.remove(&id);
            table.coverage = Coverage::Partial;
            continue;
        }
        // serde_json orders object keys. Array order remains part of the row evidence.
        if let Some(value) = row(item, digest(item.to_string().as_bytes())) {
            table.rows.insert(id, value);
        } else {
            table.coverage = Coverage::Partial;
        }
    }
    table
}

pub(super) fn pixels(bytes: &[u8]) -> Option<Pixels> {
    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    match reader.format()? {
        ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::Pnm => {}
        _ => return None,
    }
    let mut limits = Limits::default();
    limits.max_image_width = Some(4096);
    limits.max_image_height = Some(4096);
    limits.max_alloc = Some(128 << 20);
    reader.limits(limits);
    let rgba = reader.decode().ok()?.into_rgba16();
    let (width, height) = rgba.dimensions();
    if width == 0 || height == 0 {
        return None;
    }
    let mut forward = Sha256::new();
    let mut flipped = Sha256::new();
    let mut row_bytes = Vec::with_capacity(width as usize * 8);
    for row in rgba.rows() {
        row_bytes.clear();
        for pixel in row {
            row_bytes.extend(pixel.0.into_iter().flat_map(u16::to_be_bytes));
        }
        forward.update(&row_bytes);
        for pixel in row_bytes.rchunks_exact(8) {
            flipped.update(pixel);
        }
    }
    Some(Pixels {
        width,
        height,
        digest: hex::encode(forward.finalize()),
        flipped_digest: hex::encode(flipped.finalize()),
    })
}
