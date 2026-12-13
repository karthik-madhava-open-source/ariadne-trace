//! Forward flow graph: the static code map with runs laid over it.
//!
//! [`build_forward_graph`] matches each run's steps to static nodes
//! ([`matcher`]), then aggregates over runs:
//!
//! - static nodes get hit counts, runs and latency; constructs never hit are
//!   [`Coverage::Unhit`] (dead or untested paths), and a construct's hit also
//!   counts for the function that implements it;
//! - steps with no static match become [`Coverage::RuntimeOnly`] nodes keyed
//!   `runtime:<kind>:<name>`;
//! - graph-node transitions (including entry and exit) count on
//!   `MAY_ROUTE_TO` edges, a router's decision counts on its edge to the next
//!   node, and parent-child steps count on the `CALLS` or `USES_TOOL` edge that
//!   links their static nodes; a tool call counts on the `USES_TOOL` edge
//!   from the model whose output requested it (by tool-call id); an agent
//!   step that follows a sibling agent's `transfer_to_agent` call counts on
//!   `MAY_HANDOFF_TO`;
//!   transitions with no static edge become runtime-only edges.
//!
//! [`metrics`] scores matches against hand labels (precision and recall).

pub mod matcher;
pub mod metrics;

use std::collections::{BTreeMap, BTreeSet, HashMap};

use ariadne_trace_model::{
    Coverage, Edge, EdgeKind, ForwardEdge, ForwardGraph, ForwardNode, RunGraph, StaticGraph, StaticNodeKind,
    Step, StepKind, StepMatch,
};

pub use matcher::{match_run, MatchConfig, StaticIndex};

/// Static kinds that are agent constructs, as opposed to plain code units.
pub fn is_construct(kind: StaticNodeKind) -> bool {
    !matches!(kind, StaticNodeKind::Module | StaticNodeKind::Class | StaticNodeKind::Function)
}

/// Matches every run against `sg` and aggregates the forward graph.
pub fn build_forward_graph(sg: &StaticGraph, runs: &[RunGraph], cfg: MatchConfig) -> ForwardGraph {
    let idx = StaticIndex::new(sg);
    let mut agg = Agg::default();
    let mut matches = Vec::new();

    for run in runs {
        let ms = match_run(&idx, run, cfg);
        let by_step: HashMap<&str, String> =
            ms.iter().map(|m| (m.step_id.as_str(), node_key(m, run.step(&m.step_id)))).collect();
        agg.run(&idx, run, &by_step, &ms);
        matches.extend(ms);
    }

    let mut methods = BTreeMap::new();
    for m in &matches {
        let key =
            m.method.and_then(|x| serde_json::to_value(x).ok()).and_then(|v| v.as_str().map(str::to_string));
        *methods.entry(key.unwrap_or_else(|| "runtime_only".into())).or_insert(0) += 1;
    }

    ForwardGraph {
        nodes: agg.nodes(sg),
        edges: agg.edges(sg),
        matches,
        runs: runs.iter().map(|r| r.run.id.clone()).collect(),
        methods,
    }
}

/// Forward-graph node id for a matched or runtime-only step.
fn node_key(m: &StepMatch, step: Option<&Step>) -> String {
    m.static_id.clone().unwrap_or_else(|| {
        let name = step
            .and_then(|s| s.tool_name.clone().or_else(|| s.model.clone()))
            .unwrap_or_else(|| m.step_name.clone());
        let kind = serde_json::to_value(m.step_kind)
            .ok()
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_default();
        format!("runtime:{kind}:{name}")
    })
}

#[derive(Default)]
struct NodeAgg {
    hits: u64,
    runs: BTreeSet<String>,
    latency: u64,
    /// For runtime-only nodes.
    step_kind: Option<StepKind>,
    name: String,
}

#[derive(Default)]
struct EdgeAgg {
    count: u64,
    runs: BTreeSet<String>,
    gap: u64,
}

#[derive(Default)]
struct Agg {
    nodes: BTreeMap<String, NodeAgg>,
    edges: BTreeMap<(EdgeKind, String, String), EdgeAgg>,
}

impl Agg {
    fn hit(&mut self, id: &str, run: &str, latency: u64, step: Option<&Step>) {
        let n = self.nodes.entry(id.to_string()).or_default();
        n.hits += 1;
        n.runs.insert(run.to_string());
        n.latency += latency;
        if let Some(s) = step {
            n.step_kind.get_or_insert(s.kind);
            if n.name.is_empty() {
                n.name = s.tool_name.clone().or_else(|| s.model.clone()).unwrap_or_else(|| s.name.clone());
            }
        }
    }

    fn traverse(&mut self, kind: EdgeKind, from: &str, to: &str, run: &str, gap: u64) {
        let e = self.edges.entry((kind, from.to_string(), to.to_string())).or_default();
        e.count += 1;
        e.runs.insert(run.to_string());
        e.gap += gap;
    }

    fn run(&mut self, idx: &StaticIndex, run: &RunGraph, by_step: &HashMap<&str, String>, ms: &[StepMatch]) {
        let rid = run.run.id.as_str();
        for m in ms {
            let Some(step) = run.step(&m.step_id) else { continue };
            let key = &by_step[m.step_id.as_str()];
            self.hit(key, rid, step.latency_nanos(), Some(step));
            // A construct's hit is also a hit on the code that implements it.
            if let Some(cu) =
                m.static_id.as_deref().and_then(|id| idx.node(id)).and_then(|n| n.code_unit.as_deref())
            {
                if is_unit_link(cu) {
                    self.hit(cu, rid, step.latency_nanos(), None);
                }
            }
        }

        // Hand-offs: an agent step that follows a sibling agent step which
        // called `transfer_to_agent` (Google ADK runs the target next to the
        // agent that handed off, not under it).
        let mut handed_to: BTreeSet<&str> = BTreeSet::new();
        for e in run.edges_of(EdgeKind::ParentOf) {
            let Some(next) = run.step(&e.to).filter(|s| s.kind == StepKind::Agent) else { continue };
            let prev = run
                .children(&e.from)
                .into_iter()
                .filter(|s| s.kind == StepKind::Agent && s.start_unix_nano < next.start_unix_nano)
                .max_by_key(|s| s.start_unix_nano);
            let Some(prev) = prev.filter(|p| transferred(run, p)) else { continue };
            let gap = next.start_unix_nano.saturating_sub(prev.end_unix_nano);
            let (pk, nk) = (&by_step[prev.id.as_str()], &by_step[next.id.as_str()]);
            self.traverse(EdgeKind::MayHandoffTo, pk, nk, rid, gap);
            handed_to.insert(next.id.as_str());
        }

        // Parent-child: the static edge linking them, if any.
        for e in run.edges_of(EdgeKind::ParentOf) {
            let (Some(p), Some(c)) = (run.step(&e.from), run.step(&e.to)) else { continue };
            let (pk, ck) = (&by_step[p.id.as_str()], &by_step[c.id.as_str()]);
            // Workflow-to-node is graph membership, covered by route edges.
            if p.kind == StepKind::Workflow && (c.kind == StepKind::Node || ck.starts_with("node:")) {
                continue;
            }
            // Two spans of one construct (an app's runner span around its
            // workflow span).
            if pk == ck {
                continue;
            }
            // Reached by a hand-off, counted above.
            if handed_to.contains(c.id.as_str()) {
                continue;
            }
            let gap = c.start_unix_nano.saturating_sub(p.start_unix_nano);
            match static_link(idx, pk, ck) {
                Some((kind, from, to)) => self.traverse(kind, &from, &to, rid, gap),
                None => self.traverse(EdgeKind::Calls, pk, ck, rid, gap),
            }
        }

        // Model to tool: the tool step's call id appears in an earlier model
        // step's output (the tool call it requested). Earlier by start time:
        // Google ADK keeps the model span open while the tools it asked for
        // run, so the requester may not have ended yet.
        for t in run.steps.iter().filter(|s| s.kind == StepKind::Tool) {
            let Some(call_id) = t.tool_call_id.as_deref() else { continue };
            let requester = run
                .steps
                .iter()
                .filter(|s| s.kind == StepKind::Llm && s.start_unix_nano < t.start_unix_nano)
                .filter(|s| s.output.as_deref().is_some_and(|o| o.contains(call_id)))
                .max_by_key(|s| s.start_unix_nano);
            if let Some(l) = requester {
                let (lk, tk) = (&by_step[l.id.as_str()], &by_step[t.id.as_str()]);
                let gap = t.start_unix_nano.saturating_sub(l.end_unix_nano);
                self.traverse(EdgeKind::UsesTool, lk, tk, rid, gap);
            }
        }

        // Graph-node transitions under each workflow step.
        for wf in run.steps.iter().filter(|s| s.kind == StepKind::Workflow) {
            let wkey = &by_step[wf.id.as_str()];
            let gkey = matcher::graph_key(wkey);
            // Members: node steps, and steps matched to a graph node (an ADK 2
            // workflow's agents).
            let mut nodes: Vec<&Step> = run
                .children(&wf.id)
                .into_iter()
                .filter(|s| s.kind == StepKind::Node || by_step[s.id.as_str()].starts_with("node:"))
                .collect();
            if nodes.is_empty() {
                continue;
            }
            nodes.sort_by_key(|s| s.start_unix_nano);
            let mut seq: Vec<(String, u64, u64)> = Vec::new();
            if let Some(start) =
                gkey.map(|g| format!("node:{g}/__start__")).filter(|id| idx.node(id).is_some())
            {
                self.hit(&start, rid, 0, None);
                seq.push((start, wf.start_unix_nano, wf.start_unix_nano));
            }
            for n in &nodes {
                seq.push((by_step[n.id.as_str()].clone(), n.start_unix_nano, n.end_unix_nano));
            }
            if let Some(end) = gkey.map(|g| format!("node:{g}/__end__")).filter(|id| idx.node(id).is_some()) {
                self.hit(&end, rid, 0, None);
                seq.push((end, wf.end_unix_nano, wf.end_unix_nano));
            }
            for pair in seq.windows(2) {
                let ((a, _, a_end), (b, b_start, _)) = (&pair[0], &pair[1]);
                self.traverse(EdgeKind::MayRouteTo, a, b, rid, b_start.saturating_sub(*a_end));
            }
            // A router step inside a node decided the next node.
            for (i, n) in nodes.iter().enumerate() {
                let Some(next) = nodes.get(i + 1) else { continue };
                for r in run.children(&n.id).into_iter().filter(|c| c.kind == StepKind::Function) {
                    let rk = &by_step[r.id.as_str()];
                    if rk.starts_with("router:") {
                        let gap = next.start_unix_nano.saturating_sub(r.end_unix_nano);
                        self.traverse(EdgeKind::MayRouteTo, rk, &by_step[next.id.as_str()], rid, gap);
                    }
                }
            }
        }
    }

    fn nodes(&self, sg: &StaticGraph) -> Vec<ForwardNode> {
        let mut out: Vec<ForwardNode> = sg
            .nodes
            .iter()
            .map(|n| {
                let a = self.nodes.get(&n.id);
                ForwardNode {
                    id: n.id.clone(),
                    static_kind: Some(n.kind),
                    step_kind: None,
                    name: n.name.clone(),
                    file: Some(n.file.clone()),
                    line: Some(n.line_start),
                    coverage: if a.is_some_and(|a| a.hits > 0) { Coverage::Hit } else { Coverage::Unhit },
                    hits: a.map_or(0, |a| a.hits),
                    runs: a.map_or(0, |a| a.runs.len() as u64),
                    total_latency_nanos: a.map_or(0, |a| a.latency),
                }
            })
            .collect();
        for (id, a) in self.nodes.iter().filter(|(id, _)| id.starts_with("runtime:")) {
            out.push(ForwardNode {
                id: id.clone(),
                static_kind: None,
                step_kind: a.step_kind,
                name: a.name.clone(),
                file: None,
                line: None,
                coverage: Coverage::RuntimeOnly,
                hits: a.hits,
                runs: a.runs.len() as u64,
                total_latency_nanos: a.latency,
            });
        }
        out
    }

    fn edges(&self, sg: &StaticGraph) -> Vec<ForwardEdge> {
        let mut out: Vec<ForwardEdge> = sg
            .edges
            .iter()
            .filter(|e| e.kind != EdgeKind::DefinedIn)
            .map(|e| {
                let a = self.edges.get(&(e.kind, e.from.clone(), e.to.clone()));
                ForwardEdge {
                    kind: e.kind,
                    from: e.from.clone(),
                    to: e.to.clone(),
                    coverage: if a.is_some() { Coverage::Hit } else { Coverage::Unhit },
                    count: a.map_or(0, |a| a.count),
                    runs: a.map_or(0, |a| a.runs.len() as u64),
                    confidence: e.confidence,
                    total_gap_nanos: a.map_or(0, |a| a.gap),
                }
            })
            .collect();
        let known: BTreeSet<(EdgeKind, &str, &str)> =
            sg.edges.iter().map(|e| (e.kind, e.from.as_str(), e.to.as_str())).collect();
        for ((kind, from, to), a) in &self.edges {
            if known.contains(&(*kind, from.as_str(), to.as_str())) {
                continue;
            }
            out.push(ForwardEdge {
                kind: *kind,
                from: from.clone(),
                to: to.clone(),
                coverage: Coverage::RuntimeOnly,
                count: a.count,
                runs: a.runs.len() as u64,
                confidence: None,
                total_gap_nanos: a.gap,
            });
        }
        out
    }
}

/// The static edge from parent node `p` to child node `c`, looking through
/// each node's implementing code unit: e.g. graph node `planner` reaches model
/// `scripted-planner` through `fn planner` CALLS `model:scripted-planner`.
fn static_link(idx: &StaticIndex, p: &str, c: &str) -> Option<(EdgeKind, String, String)> {
    let with_unit = |id: &str| -> Vec<String> {
        let mut v = vec![id.to_string()];
        if let Some(cu) = idx.node(id).and_then(|n| n.code_unit.clone()) {
            if is_unit_link(&cu) {
                v.push(cu);
            }
        }
        v
    };
    let targets = with_unit(c);
    for from in with_unit(p) {
        for (kind, to) in idx.out(&from) {
            if *kind != EdgeKind::DefinedIn && targets.iter().any(|t| t == to) {
                return Some((*kind, from.clone(), to.to_string()));
            }
        }
    }
    None
}

/// Whether a construct's `code_unit` is something its hits and edges carry
/// over to: a function or class, or (for an ADK 2 workflow node) the agent or
/// nested workflow it runs. Modules are not.
fn is_unit_link(code_unit: &str) -> bool {
    ["fn:", "class:", "agent:", "graph:"].iter().any(|p| code_unit.starts_with(p))
}

/// Whether `agent` handed off: a `transfer_to_agent` tool step below it.
fn transferred(run: &RunGraph, agent: &Step) -> bool {
    let mut stack = vec![agent.id.as_str()];
    while let Some(id) = stack.pop() {
        for c in run.children(id) {
            if c.kind == StepKind::Tool && c.tool_name.as_deref() == Some(HANDOFF_TOOL) {
                return true;
            }
            if c.kind != StepKind::Agent {
                stack.push(c.id.as_str());
            }
        }
    }
    false
}

/// Google ADK's hand-off tool.
const HANDOFF_TOOL: &str = "transfer_to_agent";

/// The `INSTANCE_OF` edges for a set of matches, for storing alongside a run.
pub fn instance_of_edges(matches: &[StepMatch]) -> Vec<Edge> {
    matches
        .iter()
        .filter_map(|m| {
            Some(Edge {
                kind: EdgeKind::InstanceOf,
                from: m.step_id.clone(),
                to: m.static_id.clone()?,
                method: m.method,
                confidence: m.confidence,
            })
        })
        .collect()
}
