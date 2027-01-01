use super::{valid_evidence_path, Pipeline, Result};
use crate::tree;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

const MAX_ROWS: usize = 10000;
const MAX_COLUMNS: usize = 64;
const MAX_BYTES: u64 = 2 << 20;

#[derive(Default, Serialize)]
struct Column {
    inferred_types: BTreeSet<&'static str>,
    missing: usize,
    numeric: usize,
    mean: Option<f64>,
    min: Option<f64>,
    max: Option<f64>,
}

impl Column {
    fn observe(&mut self, value: &Value) {
        let kind = match value {
            Value::Null => return,
            Value::Number(n) => {
                let x = n.as_f64().expect("finite JSON number");
                self.numeric += 1;
                let n = self.numeric as f64;
                self.mean = Some(self.mean.unwrap_or_default() * ((n - 1.) / n) + x / n);
                self.min = Some(self.min.unwrap_or(x).min(x));
                self.max = Some(self.max.unwrap_or(x).max(x));
                "number"
            }
            Value::String(_) => "string",
            Value::Bool(_) => "boolean",
            Value::Object(_) => "object",
            Value::Array(_) => "array",
        };
        self.missing -= 1;
        self.inferred_types.insert(kind);
    }
}

#[derive(Serialize)]
#[serde(tag = "coverage", rename_all = "snake_case")]
enum Summary {
    Unknown {
        reason: &'static str,
    },
    Complete {
        rows: usize,
        columns: Columns,
    },
    Partial {
        sampled_rows: usize,
        columns: Columns,
    },
}
type Columns = BTreeMap<String, Column>;

fn column<'a>(columns: &'a mut Columns, key: &str, rows: usize) -> Option<&'a mut Column> {
    if key.trim().is_empty()
        || key.len() > 128
        || key.chars().any(char::is_control)
        || (columns.len() >= MAX_COLUMNS && !columns.contains_key(key))
    {
        return None;
    }
    Some(columns.entry(key.to_owned()).or_insert_with(|| Column {
        missing: rows,
        ..Default::default()
    }))
}

fn summarize(path: &str, bytes: &[u8]) -> Option<Summary> {
    let mut columns = Columns::new();
    let mut rows = 0;
    let partial = if path.ends_with(".csv") {
        let mut reader = csv::Reader::from_reader(bytes);
        let headers = reader.headers().ok()?.clone();
        if headers.is_empty() || headers.len() > MAX_COLUMNS {
            return None;
        }
        for name in headers.iter() {
            column(&mut columns, name, 0)?;
        }
        if columns.len() != headers.len() {
            return None;
        }
        let mut records = reader.records();
        for record in records.by_ref().take(MAX_ROWS) {
            let record = record.ok()?;
            for (name, field) in headers.iter().zip(record.iter()) {
                let col = columns.get_mut(name)?;
                col.missing += 1;
                let value = match field {
                    "" => Value::Null,
                    "true" | "false" => Value::Bool(field == "true"),
                    _ => field
                        .parse::<f64>()
                        .ok()
                        .and_then(serde_json::Number::from_f64)
                        .map(Value::Number)
                        .unwrap_or_else(|| Value::String(field.to_owned())),
                };
                col.observe(&value);
            }
            rows += 1;
        }
        if rows == 0 {
            return None;
        }
        records.next().is_some()
    } else {
        let data: Value = serde_json::from_slice(bytes).ok()?;
        let records = data.as_array()?;
        for record in records.iter().take(MAX_ROWS) {
            rows += 1;
            for col in columns.values_mut() {
                col.missing += 1;
            }
            for (name, value) in record.as_object()? {
                column(&mut columns, name, rows)?.observe(value);
            }
        }
        records.len() > MAX_ROWS
    };
    Some(if partial {
        Summary::Partial {
            sampled_rows: rows,
            columns,
        }
    } else {
        Summary::Complete { rows, columns }
    })
}

pub(super) fn validate(path: &str) -> Result<()> {
    if !valid_evidence_path(path)
        || tree::is_likely_secret(path)
        || path.chars().any(char::is_control)
    {
        return Err("invalid or sensitive evidence path".into());
    }
    Ok(())
}

#[derive(Serialize)]
struct Profile<'a> {
    snapshot: i64,
    path: &'a str,
    digest: Option<String>,
    #[serde(flatten)]
    summary: Summary,
}

fn read<'a>(pipeline: &Pipeline, path: &'a str, snapshot: i64) -> Result<Profile<'a>> {
    let version = pipeline.saved_version(snapshot, path)?;
    let summary = match &version {
        None => Summary::Unknown { reason: "missing" },
        Some(v) if v.size > MAX_BYTES => Summary::Unknown {
            reason: "byte_limit",
        },
        Some(_) if !path.ends_with(".csv") && !path.ends_with(".json") => Summary::Unknown {
            reason: "unsupported",
        },
        Some(v) => summarize(path, &pipeline.evidence_bytes(v)?).unwrap_or(Summary::Unknown {
            reason: "invalid_or_unsupported_shape",
        }),
    };
    Ok(Profile {
        snapshot,
        path,
        digest: version.map(|v| v.digest),
        summary,
    })
}

fn delta(old: &Summary, new: &Summary) -> Value {
    let (
        Summary::Complete {
            rows: a,
            columns: left,
        },
        Summary::Complete {
            rows: b,
            columns: right,
        },
    ) = (old, new)
    else {
        return Value::Null;
    };
    let mut columns = BTreeMap::new();
    for key in left.keys().chain(right.keys()).collect::<BTreeSet<_>>() {
        let change = match (left.get(key), right.get(key)) {
            (Some(x), Some(y)) => json!({
                "schema":if x.inferred_types==y.inferred_types{"same"}else{"changed"},
                "missing":y.missing as i64-x.missing as i64,
                "mean":y.mean.zip(x.mean).map(|(y,x)|y-x),
            }),
            (Some(_), None) => json!({"schema":"removed"}),
            _ => json!({"schema":"added"}),
        };
        columns.insert(key, change);
    }
    json!({"rows":*b as i64-*a as i64,"columns":columns})
}

pub(super) fn compare(
    pipeline: &Pipeline,
    path: &str,
    from: Option<i64>,
    to: i64,
) -> Result<Value> {
    validate(path)?;
    let current = read(pipeline, path, to)?;
    let baseline = from.map(|id| read(pipeline, path, id)).transpose()?;
    let changes = baseline
        .as_ref()
        .map(|p| delta(&p.summary, &current.summary));
    Ok(json!({"current":current,"baseline":baseline,"delta":changes}))
}
