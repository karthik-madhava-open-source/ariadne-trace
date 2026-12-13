//! Match precision and recall against hand labels.
//!
//! A label file lists rules; each rule picks steps by kind and name (and model,
//! for LLM steps) and gives the static node they should match, or `null` for
//! steps that should stay runtime-only. A wrong match counts as both a false
//! positive and a false negative.

use std::collections::BTreeMap;

use ariadne_trace_model::{RunGraph, StepKind, StepMatch};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Labels {
    /// What the labels describe, for reports.
    pub agent: String,
    pub rules: Vec<LabelRule>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LabelRule {
    pub kind: StepKind,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Expected static node, or `None` for runtime-only.
    pub expected: Option<String>,
}

impl Labels {
    fn expected(&self, kind: StepKind, name: &str, model: Option<&str>) -> Option<&Option<String>> {
        self.rules
            .iter()
            .find(|r| r.kind == kind && r.name == name && r.model.as_deref().is_none_or(|m| Some(m) == model))
            .map(|r| &r.expected)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Counts {
    pub tp: u64,
    pub fp: u64,
    #[serde(rename = "fn")]
    pub fn_: u64,
    /// Correctly left runtime-only.
    pub tn: u64,
}

impl Counts {
    pub fn precision(&self) -> f64 {
        ratio(self.tp, self.tp + self.fp)
    }

    pub fn recall(&self) -> f64 {
        ratio(self.tp, self.tp + self.fn_)
    }
}

fn ratio(a: u64, b: u64) -> f64 {
    if b == 0 {
        1.0
    } else {
        a as f64 / b as f64
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct MatchMetrics {
    pub labelled: u64,
    /// Steps no rule covers; left out of the counts.
    pub unlabelled: u64,
    pub overall: Counts,
    pub precision: f64,
    pub recall: f64,
    /// Counts per step kind.
    pub by_kind: BTreeMap<String, Counts>,
    /// Mismatches, as `step kind/name: got -> expected`.
    pub errors: Vec<String>,
}

/// Scores `matches` (from any number of runs in `runs`) against `labels`.
pub fn evaluate(runs: &[RunGraph], matches: &[StepMatch], labels: &Labels) -> MatchMetrics {
    let mut m = MatchMetrics::default();
    for sm in matches {
        let step = runs.iter().find(|r| r.run.id == sm.run_id).and_then(|r| r.step(&sm.step_id));
        let model = step.and_then(|s| s.model.as_deref());
        let Some(expected) = labels.expected(sm.step_kind, &sm.step_name, model) else {
            m.unlabelled += 1;
            continue;
        };
        m.labelled += 1;
        let kind = serde_json::to_value(sm.step_kind)
            .ok()
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_default();
        let k = m.by_kind.entry(kind.clone()).or_default();
        let got = &sm.static_id;
        for c in [&mut m.overall, k] {
            match (got, expected) {
                (Some(g), Some(e)) if g == e => c.tp += 1,
                (None, None) => c.tn += 1,
                (Some(_), Some(_)) => {
                    c.fp += 1;
                    c.fn_ += 1;
                }
                (Some(_), None) => c.fp += 1,
                (None, Some(_)) => c.fn_ += 1,
            }
        }
        if got != expected {
            m.errors.push(format!(
                "{kind}/{}: {} -> {}",
                sm.step_name,
                got.as_deref().unwrap_or("runtime-only"),
                expected.as_deref().unwrap_or("runtime-only")
            ));
        }
    }
    m.errors.sort();
    m.errors.dedup();
    m.precision = m.overall.precision();
    m.recall = m.overall.recall();
    m
}
