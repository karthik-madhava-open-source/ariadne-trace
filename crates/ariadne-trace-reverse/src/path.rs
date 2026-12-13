//! Causal path: walk `FEEDS` edges backwards from one output.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

use ariadne_trace_model::{Edge, EdgeKind, MatchMethod, RunGraph};
use serde::{Deserialize, Serialize};

use crate::dataflow::RunIndex;

#[derive(Debug, Clone, Copy)]
pub struct PathConfig {
    /// Edges below this confidence are not followed.
    pub min_confidence: f64,
    /// Follow embedding edges (off by default: they are unconfirmed).
    pub follow_embeddings: bool,
}

impl Default for PathConfig {
    fn default() -> Self {
        Self { min_confidence: 0.6, follow_embeddings: false }
    }
}

/// Everything that influenced one output.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CausalPath {
    pub run_id: String,
    /// The step whose output was traced.
    pub target: String,
    /// Steps on the path that do work themselves (not containers), in start
    /// order. The target is last unless something started after it fed it.
    pub steps: Vec<String>,
    /// Hops from the target along followed edges (target = 0).
    pub depth: BTreeMap<String, usize>,
    /// Containers (graph nodes, workflows, agent loops) holding a step on the path.
    pub containers: Vec<String>,
    /// The `FEEDS` edges followed.
    pub edges: Vec<Edge>,
    /// Non-container steps that ran but fed nothing into the target.
    pub pruned: Vec<String>,
}

/// The step whose output is the run's final output: the latest-ending
/// non-container step whose content a root step re-emits, or failing that the
/// latest-ending non-container step.
pub fn default_target(ix: &RunIndex, feeds: &[Edge]) -> Option<String> {
    let roots: HashSet<&str> =
        ix.run.steps.iter().map(|s| s.id.as_str()).filter(|id| !ix.parent.contains_key(id)).collect();
    // Containment edges chain upward: leaf -> node -> workflow.
    let mut up: HashMap<&str, Vec<&str>> = HashMap::new();
    for e in feeds.iter().filter(|e| e.method == Some(MatchMethod::Containment)) {
        up.entry(e.to.as_str()).or_default().push(e.from.as_str());
    }
    let mut leaves = Vec::new();
    let mut seen = HashSet::new();
    let mut q: VecDeque<&str> = roots.iter().copied().collect();
    while let Some(x) = q.pop_front() {
        for &c in up.get(x).map(Vec::as_slice).unwrap_or(&[]) {
            if seen.insert(c) {
                if !ix.is_container(c) {
                    leaves.push(c);
                }
                q.push_back(c);
            }
        }
    }
    let latest = |ids: &mut dyn Iterator<Item = &str>| {
        ids.filter_map(|id| ix.pos.get(id).map(|&i| (ix.step(i).end_unix_nano, i, id)))
            .max()
            .map(|(_, _, id)| id.to_string())
    };
    latest(&mut leaves.iter().copied())
        .or_else(|| latest(&mut ix.run.steps.iter().map(|s| s.id.as_str()).filter(|id| !ix.is_container(id))))
}

/// Walks back from `target` (default: [`default_target`]).
pub fn causal_path(
    ix: &RunIndex,
    feeds: &[Edge],
    target: Option<&str>,
    cfg: PathConfig,
) -> Option<CausalPath> {
    let target = match target {
        Some(t) => t.to_string(),
        None => default_target(ix, feeds)?,
    };
    ix.pos.get(target.as_str())?;

    let follow = |e: &Edge| {
        e.kind == EdgeKind::Feeds
            && e.method != Some(MatchMethod::Containment)
            && (cfg.follow_embeddings || e.method != Some(MatchMethod::Embedding))
            && e.confidence.unwrap_or(1.0) >= cfg.min_confidence
    };
    let mut into: HashMap<&str, Vec<&Edge>> = HashMap::new();
    for e in feeds.iter().filter(|e| follow(e)) {
        into.entry(e.to.as_str()).or_default().push(e);
    }

    // A container on the path (because a step inside it is) pulls in the
    // edges into the container itself, such as the router that chose it.
    let mut depth: BTreeMap<String, usize> = BTreeMap::new();
    let mut containers: HashSet<&str> = HashSet::new();
    let mut followed: Vec<Edge> = Vec::new();
    let mut q: VecDeque<(String, usize)> = VecDeque::from([(target.clone(), 0)]);
    depth.insert(target.clone(), 0);
    while let Some((x, d)) = q.pop_front() {
        let mut sinks: Vec<&str> = vec![ix.run.steps[ix.pos[x.as_str()]].id.as_str()];
        for a in ix.ancestors(&x) {
            if containers.insert(a) {
                sinks.push(a);
            }
        }
        for sink in sinks {
            for e in into.get(sink).map(Vec::as_slice).unwrap_or(&[]) {
                followed.push((*e).clone());
                if !depth.contains_key(&e.from) {
                    depth.insert(e.from.clone(), d + 1);
                    q.push_back((e.from.clone(), d + 1));
                }
            }
        }
    }

    let order = |id: &str| ix.pos.get(id).copied().unwrap_or(usize::MAX);
    let mut steps: Vec<String> = depth.keys().filter(|id| !ix.is_container(id)).cloned().collect();
    steps.sort_by_key(|id| order(id));
    let mut containers: Vec<String> = containers.into_iter().map(str::to_string).collect();
    containers.sort_by_key(|id| order(id));
    followed.sort_by_key(|e| (order(&e.from), order(&e.to)));
    followed.dedup();
    let pruned = ix
        .run
        .steps
        .iter()
        .map(|s| s.id.clone())
        .filter(|id| !ix.is_container(id) && !depth.contains_key(id))
        .collect();

    Some(CausalPath {
        run_id: ix.run.run.id.clone(),
        target,
        steps,
        depth,
        containers,
        edges: followed,
        pruned,
    })
}

/// Convenience: index the run, infer edges and walk back from the default target.
pub fn trace_run(
    run: &RunGraph,
    df: &crate::DataflowConfig,
    cfg: PathConfig,
) -> (Vec<Edge>, Option<CausalPath>) {
    let ix = RunIndex::new(run, df.min_unit_len);
    let feeds = crate::dataflow::infer_feeds_indexed(&ix, df);
    let path = causal_path(&ix, &feeds, None, cfg);
    (feeds, path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dataflow::tests::{graph, step};
    use crate::DataflowConfig;
    use ariadne_trace_model::StepKind;

    #[test]
    fn chatter_that_never_reaches_the_output_is_pruned() {
        let g = graph(
            vec![
                step("search", StepKind::Tool, "search", "q", "Revenue in 2025 was 4.2 million dollars.", 1),
                step(
                    "gossip",
                    StepKind::Llm,
                    "critic",
                    "hi",
                    "I think we should discuss the weather today.",
                    2,
                ),
                step(
                    "reply",
                    StepKind::Llm,
                    "critic",
                    "i think we should discuss the weather today.",
                    "Sure, it is sunny outside.",
                    3,
                ),
                step(
                    "answer",
                    StepKind::Llm,
                    "writer",
                    "revenue in 2025 was 4.2 million dollars.",
                    "Final: 4.2 million dollars revenue.",
                    4,
                ),
            ],
            &[],
        );
        let (_, p) = trace_run(&g, &DataflowConfig::default(), PathConfig::default());
        let p = p.unwrap();
        assert_eq!(p.target, "answer");
        assert_eq!(p.steps, vec!["search", "answer"]);
        assert_eq!(p.pruned, vec!["gossip", "reply"]);
        assert_eq!(p.depth["search"], 1);
    }
}
