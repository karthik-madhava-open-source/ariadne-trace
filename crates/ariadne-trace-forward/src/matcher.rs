//! Links runtime steps to static nodes (`INSTANCE_OF`).
//!
//! Tiers run in the order the design spec sets, and the first tier that gives a
//! unique answer wins:
//!
//! 1. Registered name: graph name (or GenAI workflow name), graph-node name,
//!    tool name, model name, agent name. Graph nodes are looked up within the graph the enclosing
//!    workflow step matched, so two graphs with a `planner` node do not clash.
//! 2. Code location: the adapter-stamped `code.file.path` and
//!    `code.line.number` pick the innermost function; a construct implemented
//!    by that function (graph node, router, tool) is preferred over the
//!    function itself.
//! 3. Signature: the step's name compared with static names of compatible
//!    kinds after normalisation, for model calls the one model client the
//!    parent step's function references, and for a workflow step the one
//!    graph that calls the agents under it.

use std::collections::{BTreeSet, HashMap};

use ariadne_trace_model::{
    EdgeKind, MatchMethod, RunGraph, StaticGraph, StaticNode, StaticNodeKind, Step, StepKind, StepMatch,
};

/// Which tiers to run. All on by default; switching tiers off measures each
/// tier's contribution.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MatchConfig {
    pub registered_name: bool,
    pub code_location: bool,
    pub signature: bool,
}

impl Default for MatchConfig {
    fn default() -> Self {
        Self { registered_name: true, code_location: true, signature: true }
    }
}

impl MatchConfig {
    pub const ALL: Self = Self { registered_name: true, code_location: true, signature: true };
    pub const NO_REGISTERED_NAME: Self =
        Self { registered_name: false, code_location: true, signature: true };
    pub const CODE_LOCATION_ONLY: Self =
        Self { registered_name: false, code_location: true, signature: false };
    pub const SIGNATURE_ONLY: Self = Self { registered_name: false, code_location: false, signature: true };
}

pub const CONF_NAME: f64 = 1.0;
pub const CONF_CODE_CONSTRUCT: f64 = 0.9;
pub const CONF_CODE_UNIT: f64 = 0.8;
pub const CONF_SIGNATURE_EXACT: f64 = 0.6;
pub const CONF_SIGNATURE_PARENT: f64 = 0.6;

/// Lookups over a static graph, built once and reused for every run.
pub struct StaticIndex<'a> {
    pub graph: &'a StaticGraph,
    by_id: HashMap<&'a str, &'a StaticNode>,
    by_kind_name: HashMap<(StaticNodeKind, String), Vec<&'a str>>,
    /// Construct ids per implementing code unit.
    by_code_unit: HashMap<&'a str, Vec<&'a str>>,
    /// Functions and classes per file.
    units_by_file: HashMap<&'a str, Vec<&'a StaticNode>>,
    out_edges: HashMap<&'a str, Vec<(EdgeKind, &'a str)>>,
}

impl<'a> StaticIndex<'a> {
    pub fn new(graph: &'a StaticGraph) -> Self {
        let mut idx = Self {
            graph,
            by_id: HashMap::new(),
            by_kind_name: HashMap::new(),
            by_code_unit: HashMap::new(),
            units_by_file: HashMap::new(),
            out_edges: HashMap::new(),
        };
        for n in &graph.nodes {
            idx.by_id.insert(&n.id, n);
            idx.by_kind_name.entry((n.kind, n.name.clone())).or_default().push(&n.id);
            if let Some(cu) = &n.code_unit {
                idx.by_code_unit.entry(cu).or_default().push(&n.id);
            }
            if matches!(n.kind, StaticNodeKind::Function | StaticNodeKind::Class) {
                idx.units_by_file.entry(&n.file).or_default().push(n);
            }
        }
        for e in &graph.edges {
            idx.out_edges.entry(&e.from).or_default().push((e.kind, &e.to));
        }
        idx
    }

    pub fn node(&self, id: &str) -> Option<&'a StaticNode> {
        self.by_id.get(id).copied()
    }

    pub fn out(&self, id: &str) -> &[(EdgeKind, &'a str)] {
        self.out_edges.get(id).map(Vec::as_slice).unwrap_or(&[])
    }

    fn named(&self, kind: StaticNodeKind, name: &str) -> &[&'a str] {
        self.by_kind_name.get(&(kind, name.to_string())).map(Vec::as_slice).unwrap_or(&[])
    }

    /// Static file path for a runtime path: exact, or the static path that
    /// the runtime path ends with (runtime paths may be absolute).
    fn file(&self, runtime_path: &str) -> Option<&'a str> {
        let p = runtime_path.trim_start_matches("./").replace('\\', "/");
        if let Some((k, _)) = self.units_by_file.get_key_value(p.as_str()) {
            return Some(k);
        }
        let mut hits = self.units_by_file.keys().filter(|k| p.ends_with(&format!("/{k}")));
        let first = hits.next()?;
        hits.next().is_none().then_some(*first)
    }
}

/// Graph key of a `graph:`, `node:` or `router:` id.
pub fn graph_key(id: &str) -> Option<&str> {
    if let Some(k) = id.strip_prefix("graph:") {
        return Some(k);
    }
    let rest = id.strip_prefix("node:").or_else(|| id.strip_prefix("router:"))?;
    rest.rsplit_once('/').map(|(k, _)| k)
}

/// Static kinds a step of `kind` may be an instance of, best first.
fn compatible(kind: StepKind) -> &'static [StaticNodeKind] {
    use StaticNodeKind as S;
    match kind {
        StepKind::Workflow => &[S::Graph],
        StepKind::Node => &[S::GraphNode, S::Function],
        StepKind::Tool => &[S::Tool, S::Function],
        StepKind::Llm => &[S::Model],
        StepKind::Agent | StepKind::Handoff => &[S::Agent, S::Function, S::Class],
        StepKind::Function => &[S::Router, S::Function],
        _ => &[S::Function],
    }
}

/// Registered name of the workflow a step runs: OTel GenAI's
/// `gen_ai.workflow.name`, the name in an `invoke_workflow {name}` or ADK
/// OpenInference `invocation [{app}]` span name, or the span name itself
/// (LangGraph's root span is named after the graph).
pub fn workflow_name(step: &Step) -> &str {
    if let Some(n) = step.attributes.get("gen_ai.workflow.name").and_then(|v| v.as_str()) {
        return n;
    }
    if let Some(app) = step.name.strip_prefix("invocation [").and_then(|n| n.strip_suffix(']')) {
        // OpenInference's ADK runner span, named after the app.
        return app;
    }
    step.name.strip_prefix("invoke_workflow ").unwrap_or(&step.name)
}

fn normalise(s: &str) -> String {
    s.chars().filter(|c| c.is_ascii_alphanumeric()).flat_map(char::to_lowercase).collect()
}

/// Matches every step of `run`. Steps come back in the run's step order.
pub fn match_run(idx: &StaticIndex, run: &RunGraph, cfg: MatchConfig) -> Vec<StepMatch> {
    let parent: HashMap<&str, &str> =
        run.edges_of(EdgeKind::ParentOf).map(|e| (e.to.as_str(), e.from.as_str())).collect();
    let mut matched: HashMap<&str, (String, MatchMethod, f64)> = HashMap::new();

    for step in &run.steps {
        // Graph the step runs in: the match of its nearest workflow ancestor.
        let mut graph = None;
        let mut cur = parent.get(step.id.as_str()).copied();
        while let Some(p) = cur {
            if let Some((id, ..)) = matched.get(p) {
                if id.starts_with("graph:") {
                    graph = graph_key(id);
                    break;
                }
            }
            cur = parent.get(p).copied();
        }
        let parent_match =
            parent.get(step.id.as_str()).and_then(|p| matched.get(p)).map(|(id, ..)| id.as_str());

        let ctx = Ctx { idx, run, step, graph, parent_match };
        let m = None
            .or_else(|| cfg.registered_name.then(|| ctx.by_name()).flatten())
            .or_else(|| cfg.code_location.then(|| ctx.by_code()).flatten())
            .or_else(|| cfg.signature.then(|| ctx.by_signature()).flatten());
        if let Some(m) = m {
            matched.insert(&step.id, m);
        }
    }

    // A workflow step still unmatched (ADK's OpenInference root span is named
    // after the app, not the agent): the one graph that calls the agents its
    // agent children matched.
    if cfg.signature {
        let open: Vec<&Step> = run
            .steps
            .iter()
            .filter(|s| s.kind == StepKind::Workflow && !matched.contains_key(s.id.as_str()))
            .collect();
        for wf in open {
            let children = run.children(&wf.id);
            let agents: BTreeSet<&str> = children
                .iter()
                .filter(|c| c.kind == StepKind::Agent)
                .filter_map(|c| matched.get(c.id.as_str()))
                .map(|(id, ..)| id.as_str())
                .collect();
            // Or the graph its one workflow child runs (OpenInference's ADK
            // runner span around ADK's own `invoke_workflow`).
            let inner: BTreeSet<&str> = children
                .iter()
                .filter(|c| c.kind == StepKind::Workflow)
                .filter_map(|c| matched.get(c.id.as_str()))
                .map(|(id, ..)| id.as_str())
                .collect();
            let graphs = idx.graph.nodes.iter().filter(|n| n.kind == StaticNodeKind::Graph).filter(|g| {
                inner.contains(g.id.as_str())
                    || idx.out(&g.id).iter().any(|(k, to)| *k == EdgeKind::Calls && agents.contains(to))
            });
            if let Some(g) = unique(graphs.map(|n| n.id.as_str())) {
                matched.insert(&wf.id, (g.to_string(), MatchMethod::Signature, CONF_SIGNATURE_EXACT));
            }
        }
    }

    run.steps
        .iter()
        .map(|s| {
            let m = matched.get(s.id.as_str());
            StepMatch {
                run_id: run.run.id.clone(),
                step_id: s.id.clone(),
                step_kind: s.kind,
                step_name: s.name.clone(),
                static_id: m.map(|m| m.0.clone()),
                method: m.map(|m| m.1),
                confidence: m.map(|m| m.2),
            }
        })
        .collect()
}

struct Ctx<'a, 'b> {
    idx: &'b StaticIndex<'a>,
    run: &'b RunGraph,
    step: &'b Step,
    graph: Option<&'b str>,
    parent_match: Option<&'b str>,
}

type Found = Option<(String, MatchMethod, f64)>;

fn unique<'x>(mut it: impl Iterator<Item = &'x str>) -> Option<&'x str> {
    let first = it.next()?;
    it.all(|x| x == first).then_some(first)
}

impl Ctx<'_, '_> {
    /// Whether `id` belongs to the graph this step runs in. Ids outside any
    /// graph (tools, models, functions) always do.
    fn in_graph(&self, id: &str) -> bool {
        match (graph_key(id), self.graph) {
            (Some(k), Some(g)) => k == g,
            _ => true,
        }
    }

    fn by_name(&self) -> Found {
        use StaticNodeKind as S;
        let s = self.step;
        let found = |id: &str| Some((id.to_string(), MatchMethod::RegisteredName, CONF_NAME));
        match s.kind {
            StepKind::Workflow => {
                let graphs = self.idx.named(S::Graph, workflow_name(s));
                match graphs {
                    [one] => found(one),
                    [] => None,
                    // Several graphs share the name (LangGraph's default):
                    // keep the one whose nodes cover the run's node names.
                    many => {
                        unique(many.iter().copied().filter(|g| self.covers_child_nodes(g))).and_then(found)
                    }
                }
            }
            StepKind::Node => {
                let name = s.name.strip_prefix("invoke_node ").unwrap_or(&s.name);
                unique(self.idx.named(S::GraphNode, name).iter().copied().filter(|id| self.in_graph(id)))
                    .and_then(found)
            }
            StepKind::Tool => {
                unique(self.idx.named(S::Tool, s.tool_name.as_deref()?).iter().copied()).and_then(found)
            }
            StepKind::Llm => {
                unique(self.idx.named(S::Model, s.model.as_deref()?).iter().copied()).and_then(found)
            }
            StepKind::Agent => {
                let agent = s.agent.as_deref()?;
                // An agent that is a node of the graph it runs in (an ADK 2
                // `Workflow` member) is that graph node; the node's code unit
                // is the agent.
                if let Some(g) = self.graph {
                    let id = format!("node:{g}/{agent}");
                    if let Some(n) = self.idx.node(&id) {
                        if n.code_unit.as_deref() == Some(&format!("agent:{agent}")) {
                            return found(&n.id);
                        }
                    }
                }
                unique(self.idx.named(S::Agent, agent).iter().copied()).and_then(found)
            }
            _ => None,
        }
    }

    /// Whether graph `id` has a node for every node step under this workflow step.
    fn covers_child_nodes(&self, id: &str) -> bool {
        let Some(key) = graph_key(id) else { return false };
        let names: BTreeSet<&str> = self
            .run
            .children(&self.step.id)
            .into_iter()
            .filter(|c| c.kind == StepKind::Node)
            .map(|c| c.name.as_str())
            .collect();
        !names.is_empty() && names.iter().all(|n| self.idx.node(&format!("node:{key}/{n}")).is_some())
    }

    fn by_code(&self) -> Found {
        let code = self.step.code.as_ref()?;
        let line = code.line?;
        let file = self.idx.file(&code.file)?;
        let units = self.idx.units_by_file.get(file)?;
        let fname = code.function.as_deref().map(|f| f.rsplit('.').next().unwrap_or(f));
        // Innermost unit containing the line; the stamped function name breaks
        // ties and guards against stale line numbers.
        let unit = units
            .iter()
            .filter(|u| u.line_start <= line && line <= u.line_end)
            .filter(|u| fname.is_none_or(|f| u.name.rsplit('.').next() == Some(f)))
            .max_by_key(|u| u.line_start)?;
        let constructs = self.idx.by_code_unit.get(unit.id.as_str()).map(Vec::as_slice).unwrap_or(&[]);
        for kind in compatible(self.step.kind) {
            let ids = constructs.iter().copied().filter(|id| {
                self.idx.node(id).is_some_and(|n| n.kind == *kind)
                    && self.in_graph(id)
                    && (*kind != StaticNodeKind::GraphNode
                        || self.idx.node(id).is_some_and(|n| n.name == self.step.name)
                        || constructs.iter().filter(|c| c.starts_with("node:")).count() == 1)
            });
            if let Some(id) = unique(ids) {
                return Some((id.to_string(), MatchMethod::CodeLocation, CONF_CODE_CONSTRUCT));
            }
            if unit.kind == *kind {
                return Some((unit.id.clone(), MatchMethod::CodeLocation, CONF_CODE_UNIT));
            }
        }
        None
    }

    fn by_signature(&self) -> Found {
        let s = self.step;
        // A model call under a step whose code references exactly one model.
        if s.kind == StepKind::Llm {
            let p = self.parent_match?;
            let mut sources = vec![p];
            if let Some(cu) = self.idx.node(p).and_then(|n| n.code_unit.as_deref()) {
                sources.push(cu);
            }
            let models: BTreeSet<&str> = sources
                .iter()
                .flat_map(|src| self.idx.out(src))
                .filter(|(k, to)| *k == EdgeKind::Calls && to.starts_with("model:"))
                .map(|(_, to)| *to)
                .collect();
            let mut it = models.into_iter();
            return match (it.next(), it.next()) {
                (Some(one), None) => Some((one.to_string(), MatchMethod::Signature, CONF_SIGNATURE_PARENT)),
                _ => None,
            };
        }
        let want = normalise(s.tool_name.as_deref().unwrap_or(&s.name));
        if want.is_empty() {
            return None;
        }
        for kind in compatible(s.kind) {
            let ids = self
                .idx
                .graph
                .nodes
                .iter()
                .filter(|n| n.kind == *kind)
                .filter(|n| self.in_graph(&n.id))
                .filter(|n| {
                    let short = n.name.rsplit('.').next().unwrap_or(&n.name);
                    normalise(short) == want
                });
            if let Some(id) = unique(ids.map(|n| n.id.as_str())) {
                return Some((id.to_string(), MatchMethod::Signature, CONF_SIGNATURE_EXACT));
            }
        }
        // A workflow step with no name match: the one graph covering its nodes.
        if s.kind == StepKind::Workflow {
            let graphs = self.idx.graph.nodes.iter().filter(|n| n.kind == StaticNodeKind::Graph);
            return unique(graphs.map(|n| n.id.as_str()).filter(|g| self.covers_child_nodes(g)))
                .map(|g| (g.to_string(), MatchMethod::Signature, CONF_SIGNATURE_EXACT));
        }
        None
    }
}
