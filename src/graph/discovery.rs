use super::{
    coco,
    schema::{self, Format, Schema},
    valid_evidence_path, Coverage, DatasetConfig, Indexer, MAX_COCO, MAX_COCO_PER_SNAPSHOT,
};
use crate::{pipeline::Files, tree, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

pub(super) const MAX_CANDIDATES: usize = 128;
const IMAGE_SAMPLE: usize = 16;

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Report {
    pub sources: Vec<Candidate>,
    pub truncated: bool,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Candidate {
    path: String,
    digest: String,
    #[serde(flatten)]
    evidence: Evidence,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Evidence {
    Schema {
        schema: Schema,
    },
    Coco {
        dataset: String,
        images: Option<String>,
        status: Mapping,
        sampled_images: usize,
        matched_images: usize,
    },
    CocoProbeLimited,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Mapping {
    Configured,
    Inferred,
    InferredPartial,
    AmbiguousImageRoot,
    UnresolvedImageRoot,
}

impl Report {
    pub fn counts(&self) -> (usize, usize) {
        let coco = self
            .sources
            .iter()
            .filter(|candidate| matches!(candidate.evidence, Evidence::Coco { .. }))
            .count();
        (coco, self.sources.len() - coco)
    }
}

pub(super) fn scan(
    indexer: &mut Indexer<'_>,
    files: &Files,
    paths: &dyn super::Paths,
    configured: &[DatasetConfig],
    infer_coco: bool,
    mut inferred: impl FnMut(DatasetConfig, coco::Coco),
) -> Result<(Report, BTreeSet<String>)> {
    let mut report = Report::default();
    let mut samples = BTreeSet::new();
    let mut remaining_coco = MAX_COCO_PER_SNAPSHOT;
    for (path, version) in files {
        if path == super::CONFIG || path == tree::CONFIG || !valid_evidence_path(path) {
            continue;
        }
        let manual = configured
            .iter()
            .find(|dataset| dataset.annotations == *path);
        let format = if super::interop::artifact(path).is_none() {
            Format::for_path(path)
        } else {
            None
        };
        if manual.is_none() && format.is_none() {
            continue;
        }
        if report.sources.len() == MAX_CANDIDATES {
            report.truncated = true;
            break;
        }
        let evidence = if let Some(config) = manual {
            Evidence::Coco {
                dataset: config.id.clone(),
                images: Some(config.images.clone()),
                status: Mapping::Configured,
                sampled_images: 0,
                matched_images: 0,
            }
        } else {
            let format = format.expect("known format");
            let conventional_coco = path
                .rsplit('/')
                .next()
                .is_some_and(|name| name.starts_with("instances") || name.starts_with("coco"));
            let try_coco = infer_coco
                && matches!(format, Format::Json)
                && (version.size <= schema::PREFIX_BYTES as u64 || conventional_coco);
            if try_coco && version.size <= MAX_COCO && version.size <= remaining_coco {
                remaining_coco -= version.size;
                let coco = indexer.extract_coco(version)?;
                if [
                    coco.images.coverage,
                    coco.categories.coverage,
                    coco.annotations.coverage,
                ]
                .iter()
                .all(|coverage| *coverage != Coverage::Missing)
                {
                    let dataset = format!("coco-{}", &coco::digest(path.as_bytes())[..56]);
                    let (status, images, matched_images, sampled_images) =
                        image_root(paths, &coco, &mut samples)?;
                    if let Some(images) = images.clone() {
                        inferred(
                            DatasetConfig {
                                id: dataset.clone(),
                                annotations: path.clone(),
                                images,
                                transformations: Vec::new(),
                            },
                            coco,
                        );
                    }
                    Evidence::Coco {
                        dataset,
                        images,
                        status,
                        sampled_images,
                        matched_images,
                    }
                } else {
                    probe_schema(indexer, format, version)?
                }
            } else if try_coco {
                Evidence::CocoProbeLimited
            } else {
                probe_schema(indexer, format, version)?
            }
        };
        report.sources.push(Candidate {
            path: path.clone(),
            digest: version.digest.clone(),
            evidence,
        });
    }
    Ok((report, samples))
}

fn probe_schema(
    indexer: &mut Indexer<'_>,
    format: Format,
    version: &crate::pipeline::Version,
) -> Result<Evidence> {
    let (extractor, kind) = format.cache_identity();
    let schema = indexer.extract(extractor, kind, version, |pipeline, version| {
        schema::probe(format, &pipeline.evidence_blob(version)?)
    })?;
    Ok(Evidence::Schema { schema })
}

fn image_root(
    paths: &dyn super::Paths,
    coco: &coco::Coco,
    dependencies: &mut BTreeSet<String>,
) -> Result<(Mapping, Option<String>, usize, usize)> {
    let sample: BTreeSet<_> = coco
        .images
        .rows
        .values()
        .map(|image| image.path.as_str())
        .take(IMAGE_SAMPLE)
        .collect();
    let mut best = None;
    let mut score = 0;
    let mut tied = false;
    for &name in &sample {
        dependencies.insert(name.to_owned());
        paths.matching(name, &mut |path| {
            let root = if path == name {
                "."
            } else if let Some(root) = path
                .strip_suffix(name)
                .and_then(|p| p.strip_suffix('/'))
                .filter(|p| valid_evidence_path(p))
            {
                root
            } else {
                return Ok(());
            };
            let mut matches = 1;
            for &other in &sample {
                if other == name {
                    continue;
                }
                let full = if root == "." {
                    other.to_owned()
                } else {
                    format!("{root}/{other}")
                };
                if paths.contains(&full)? {
                    // Count a root only at its first matching sample.
                    if other < name {
                        return Ok(());
                    }
                    matches += 1;
                }
            }
            if matches > score {
                score = matches;
                best = Some(root.to_owned());
                tied = false;
            } else if matches == score {
                tied = true;
            }
            Ok(())
        })?;
    }
    let state = if score == 0 {
        Mapping::UnresolvedImageRoot
    } else if tied {
        Mapping::AmbiguousImageRoot
    } else if score == sample.len() {
        Mapping::Inferred
    } else {
        Mapping::InferredPartial
    };
    Ok((state, if tied { None } else { best }, score, sample.len()))
}
