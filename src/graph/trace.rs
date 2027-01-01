use super::{profile, Pipeline, Result, Version};
use crate::pipeline::Declaration;
use serde::Serialize;
use serde_json::{json, Value};

#[derive(clap::Args)]
pub(crate) struct Selection {
    from: i64,
    to: i64,
    /// Saved CSV or JSON record array.
    #[arg(long)]
    dataset: String,
    /// Source or configuration path to compare before execution.
    #[arg(long)]
    code: String,
    /// Saved JSON file containing a numeric metric.
    #[arg(long)]
    metric: String,
    /// JSON pointer such as /validation/accuracy.
    #[arg(long)]
    pointer: String,
    /// Print a compact report instead of graph JSON.
    #[arg(long)]
    pub(crate) human: bool,
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Edge<'a> {
    Code {
        snapshot: i64,
        path: &'a str,
        version: Option<Version>,
    },
    Dataset {
        snapshot: i64,
        path: &'a str,
        version: Option<Version>,
    },
    Metric {
        snapshot: i64,
        path: &'a str,
        pointer: &'a str,
        version: Option<Version>,
        value: Option<f64>,
        unknown_reason: Option<&'static str>,
    },
}

#[derive(Serialize)]
struct Run<'a> {
    before: i64,
    after: i64,
    exit_code: i32,
    declared: Option<Declaration>,
    edges: Vec<Edge<'a>>,
    metric_file_changed: bool,
    metric_before: Option<Version>,
}

const LIMITS: &str = "Paths are user-selected. Snapshot observations do not prove reads, writes, metric freshness or causation.";

impl Selection {
    fn metric_value(
        &self,
        pipeline: &Pipeline,
        version: Option<&Version>,
    ) -> Result<(Option<f64>, Option<&'static str>)> {
        let Some(v) = version else {
            return Ok((None, Some("missing")));
        };
        if v.size > 256 << 10 {
            return Ok((None, Some("byte_limit")));
        }
        let bytes = pipeline.evidence_bytes(v)?;
        let Some(document) = super::unique_json::parse(&bytes) else {
            return Ok((None, Some("invalid_json")));
        };
        Ok(
            match document.pointer(&self.pointer).and_then(Value::as_f64) {
                Some(x) => (Some(x), None),
                None => (None, Some("missing_or_non_numeric")),
            },
        )
    }

    fn run(&self, pipeline: &Pipeline, after: i64) -> Result<Run<'_>> {
        let run = pipeline
            .record(after)?
            .run
            .ok_or("expected a run after snapshot")?;
        let before = run.before;
        let mut edges = Vec::new();
        for snapshot in [before, after] {
            edges.push(Edge::Code {
                snapshot,
                path: &self.code,
                version: pipeline.saved_version(snapshot, &self.code)?,
            });
            edges.push(Edge::Dataset {
                snapshot,
                path: &self.dataset,
                version: pipeline.saved_version(snapshot, &self.dataset)?,
            });
        }
        let prior = pipeline.saved_version(before, &self.metric)?;
        let version = pipeline.saved_version(after, &self.metric)?;
        let metric_file_changed =
            prior.as_ref().map(|v| &v.digest) != version.as_ref().map(|v| &v.digest);
        let (value, unknown_reason) = self.metric_value(pipeline, version.as_ref())?;
        edges.push(Edge::Metric {
            snapshot: after,
            path: &self.metric,
            pointer: &self.pointer,
            version,
            value,
            unknown_reason,
        });
        Ok(Run {
            before,
            after,
            exit_code: run.exit_code,
            declared: run.declared,
            edges,
            metric_file_changed,
            metric_before: prior,
        })
    }

    pub(super) fn execute(&self, pipeline: &Pipeline) -> Result<()> {
        for path in [&self.code, &self.dataset, &self.metric] {
            profile::validate(path)?;
        }
        if self.pointer.len() > 512
            || !self.pointer.starts_with('/')
            || self
                .pointer
                .split('~')
                .skip(1)
                .any(|part| !part.starts_with(['0', '1']))
            || self.pointer.chars().any(char::is_control)
        {
            return Err("expected a JSON pointer starting with / up to 512 bytes with only ~0 and ~1 escapes".into());
        }
        let baseline = self.run(pipeline, self.from)?;
        let current = self.run(pipeline, self.to)?;
        let profiles = profile::compare(pipeline, &self.dataset, Some(self.from), self.to)?;
        let code_changed = baseline.code() != current.code();
        let metric_delta = current
            .value()
            .zip(baseline.value())
            .map(|(b, a)| b - a)
            .filter(|x| x.is_finite());
        use std::io::Write;
        let mut out = std::io::stdout().lock();
        if self.human {
            writeln!(
                out,
                "Metric {}{} | dataset {} | code {}",
                self.metric, self.pointer, self.dataset, self.code
            )?;
            for run in [&baseline, &current] {
                writeln!(
                    out,
                    "Run {} -> {} | exit {} | metric {} | metric file changed {} | declared {}",
                    run.before,
                    run.after,
                    run.exit_code,
                    run.value()
                        .map_or_else(|| "unknown".to_owned(), |n| n.to_string()),
                    run.metric_file_changed,
                    serde_json::to_string(&run.declared)?
                )?;
            }
            writeln!(
                out,
                "Metric delta {} | pre-run code changed {} | row delta {}",
                json!(metric_delta),
                code_changed,
                profiles["delta"]["rows"]
            )?;
            writeln!(out, "{LIMITS}")?;
        } else {
            writeln!(
                out,
                "{}",
                serde_json::to_string_pretty(
                    &json!({"baseline":baseline,"current":current,"code_changed":code_changed,"metric_delta":metric_delta,"profiles":profiles,"limits":LIMITS})
                )?
            )?;
        }
        Ok(())
    }
}

impl Run<'_> {
    fn code(&self) -> Option<&Version> {
        self.edges.iter().find_map(|edge| match edge {
            Edge::Code {
                snapshot, version, ..
            } if *snapshot == self.before => version.as_ref(),
            _ => None,
        })
    }
    fn value(&self) -> Option<f64> {
        self.edges.iter().find_map(|edge| match edge {
            Edge::Metric { value, .. } => *value,
            _ => None,
        })
    }
}
