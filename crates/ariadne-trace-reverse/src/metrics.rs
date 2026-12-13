//! Edge precision and recall against hand-labelled runs.
//!
//! Labels name steps by signature `kind:name#n` (the n-th step of that kind and
//! name in the run, from 0), so they survive re-capturing a run with new ids.

use std::collections::{BTreeSet, HashMap};

use ariadne_trace_model::{Edge, MatchMethod, RunGraph};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct EdgeLabels {
    /// Expected data-flow edges, `[from, to]` as step signatures. Containment
    /// edges are structural and not labelled.
    pub feeds: Vec<[String; 2]>,
    /// Steps expected on the causal path of the final output.
    #[serde(default)]
    pub path: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EdgeReport {
    pub precision: f64,
    pub recall: f64,
    pub true_positive: usize,
    pub false_positive: Vec<[String; 2]>,
    pub false_negative: Vec<[String; 2]>,
}

/// `kind:name#n` for every step.
pub fn signatures(run: &RunGraph) -> HashMap<String, String> {
    let mut seen: HashMap<String, usize> = HashMap::new();
    run.steps
        .iter()
        .map(|s| {
            let kind = serde_json::to_value(s.kind)
                .ok()
                .and_then(|v| v.as_str().map(str::to_string))
                .unwrap_or_default();
            let name = s.tool_name.clone().unwrap_or_else(|| s.name.clone());
            let base = format!("{kind}:{name}");
            let n = seen.entry(base.clone()).or_default();
            let sig = format!("{base}#{n}");
            *n += 1;
            (s.id.clone(), sig)
        })
        .collect()
}

pub fn evaluate_edges(run: &RunGraph, feeds: &[Edge], labels: &EdgeLabels) -> EdgeReport {
    let sig = signatures(run);
    let got: BTreeSet<[String; 2]> = feeds
        .iter()
        .filter(|e| e.method != Some(MatchMethod::Containment))
        .filter_map(|e| Some([sig.get(&e.from)?.clone(), sig.get(&e.to)?.clone()]))
        .collect();
    let want: BTreeSet<[String; 2]> = labels.feeds.iter().cloned().collect();
    let tp = got.intersection(&want).count();
    let ratio = |a: usize, b: usize| if b == 0 { 1.0 } else { a as f64 / b as f64 };
    EdgeReport {
        precision: ratio(tp, got.len()),
        recall: ratio(tp, want.len()),
        true_positive: tp,
        false_positive: got.difference(&want).cloned().collect(),
        false_negative: want.difference(&got).cloned().collect(),
    }
}
