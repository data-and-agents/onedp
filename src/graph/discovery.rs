use super::{
    coco,
    schema::{self, Format, Schema},
    valid_evidence_path, Coverage, DatasetConfig, Indexer, MAX_COCO, MAX_COCO_PER_SNAPSHOT,
};
use crate::{pipeline::Files, tree, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

const MAX_CANDIDATES: usize = 128;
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
    configured: &[DatasetConfig],
    infer_coco: bool,
) -> Result<(Report, Vec<(DatasetConfig, coco::Coco)>)> {
    let mut report = Report::default();
    let mut inferred = Vec::new();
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
                    let (status, images, matched_images, sampled_images) = image_root(files, &coco);
                    if let Some(images) = images.clone() {
                        inferred.push((
                            DatasetConfig {
                                id: dataset.clone(),
                                annotations: path.clone(),
                                images,
                                transformations: Vec::new(),
                            },
                            coco,
                        ));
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
    Ok((report, inferred))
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

fn image_root(files: &Files, coco: &coco::Coco) -> (Mapping, Option<String>, usize, usize) {
    let sample: BTreeSet<_> = coco
        .images
        .rows
        .values()
        .map(|image| image.path.as_str())
        .take(IMAGE_SAMPLE)
        .collect();
    let mut scores = BTreeMap::<&str, usize>::new();
    for name in &sample {
        for path in files.keys() {
            if path == name {
                *scores.entry(".").or_default() += 1;
            } else if let Some(root) = path
                .strip_suffix(name)
                .and_then(|root| root.strip_suffix('/'))
                .filter(|root| valid_evidence_path(root))
            {
                *scores.entry(root).or_default() += 1;
            }
        }
    }
    let Some(score) = scores.values().copied().max() else {
        return (Mapping::UnresolvedImageRoot, None, 0, sample.len());
    };
    let mut best = scores.into_iter().filter(|(_, matched)| *matched == score);
    let (root, _) = best.next().expect("maximum exists");
    if best.next().is_some() {
        return (Mapping::AmbiguousImageRoot, None, score, sample.len());
    }
    let status = if score == sample.len() {
        Mapping::Inferred
    } else {
        Mapping::InferredPartial
    };
    (status, Some(root.to_owned()), score, sample.len())
}
