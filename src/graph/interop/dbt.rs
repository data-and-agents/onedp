use super::label;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

const V12: &str = "https://schemas.getdbt.com/dbt/manifest/v12.json";
const MAX_DEPENDENCIES: usize = 256;
const MAX_RESOURCES: usize = 4096;

#[derive(Serialize, Deserialize)]
pub(super) struct Resource {
    pub resource_type: String,
    pub depends_on: BTreeSet<String>,
    pub dependencies_known: bool,
}

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Manifest {
    pub project: Option<String>,
    pub resources: BTreeMap<String, Resource>,
    pub invalid: usize,
    pub unsupported: bool,
    pub limited: bool,
}

pub(super) fn parse(bytes: &[u8]) -> Manifest {
    let mut manifest = Manifest::default();
    let Ok(root) = serde_json::from_slice::<Value>(bytes) else {
        manifest.invalid = 1;
        return manifest;
    };
    let Some(metadata) = root.get("metadata").and_then(Value::as_object) else {
        manifest.invalid = 1;
        return manifest;
    };
    match metadata.get("dbt_schema_version").and_then(Value::as_str) {
        Some(V12) => {}
        Some(_) => {
            manifest.unsupported = true;
            return manifest;
        }
        None => {
            manifest.invalid = 1;
            return manifest;
        }
    }
    manifest.project = ["project_id", "project_name"]
        .into_iter()
        .find_map(|key| {
            metadata
                .get(key)
                .and_then(Value::as_str)
                .filter(|value| label(value))
        })
        .map(str::to_owned);
    for table in ["nodes", "sources"] {
        let Some(rows) = root.get(table).and_then(Value::as_object) else {
            manifest.invalid += 1;
            continue;
        };
        for (id, row) in rows {
            if manifest.resources.len() + manifest.invalid >= MAX_RESOURCES {
                manifest.limited = true;
                return manifest;
            }
            let Some(resource_type) = row
                .get("resource_type")
                .and_then(Value::as_str)
                .filter(|kind| label(kind))
            else {
                manifest.invalid += 1;
                continue;
            };
            if !label(id)
                || row.get("unique_id").and_then(Value::as_str) != Some(id)
                || manifest.resources.contains_key(id)
            {
                manifest.invalid += 1;
                continue;
            }
            let mut depends_on = BTreeSet::new();
            let mut dependencies_known = table == "sources";
            if let Some(deps) = row
                .get("depends_on")
                .and_then(|value| value.get("nodes"))
                .and_then(Value::as_array)
            {
                dependencies_known = true;
                for dep in deps.iter().take(MAX_DEPENDENCIES) {
                    if let Some(id) = dep.as_str().filter(|value| label(value)) {
                        depends_on.insert(id.to_owned());
                    } else {
                        dependencies_known = false;
                    }
                }
                if deps.len() > MAX_DEPENDENCIES {
                    dependencies_known = false;
                    manifest.limited = true;
                }
            }
            manifest.resources.insert(
                id.clone(),
                Resource {
                    resource_type: resource_type.to_owned(),
                    depends_on,
                    dependencies_known,
                },
            );
        }
    }
    manifest
}
