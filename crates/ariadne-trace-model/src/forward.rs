//! Static code map and forward flow graph (step 2).
//!
//! The static pass emits a [`StaticGraph`]: code units and agent constructs
//! (graph nodes, routers, tools, models) with `CALLS`, `MAY_ROUTE_TO`,
//! `USES_TOOL` and `DEFINED_IN` edges. The merge lays runs over it and returns a
//! [`ForwardGraph`]: every static node and edge with hit counts, plus the
//! runtime-only nodes and edges the static pass could not see.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::{Edge, EdgeKind, Language, MatchMethod, SpanId, StepKind, TraceId};

/// What a static node stands for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StaticNodeKind {
    /// A Python or TypeScript module (one per file).
    Module,
    /// A class.
    Class,
    /// A function or method.
    Function,
    /// A workflow graph, such as a LangGraph `StateGraph`.
    Graph,
    /// A node registered on a workflow graph (`add_node`).
    GraphNode,
    /// A function that picks the next graph node (`add_conditional_edges`).
    Router,
    /// An agent definition.
    Agent,
    /// A tool definition (`@tool`, `function_tool`, ...).
    Tool,
    /// A model client bound at module level, such as `ChatOpenAI(model=...)`.
    Model,
}

/// One node of the static code map.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StaticNode {
    /// Stable id. Code units: `fn:<file>:<qualname>`, `class:<file>:<qualname>`,
    /// `module:<file>`. Constructs: `graph:<name>`, `node:<graph>/<name>`,
    /// `router:<qualname>`, `tool:<name>`, `model:<name>`, `agent:<name>`.
    pub id: String,
    pub kind: StaticNodeKind,
    /// Registered name for constructs (graph-node name, tool name, model
    /// name); qualified name for code units.
    pub name: String,
    pub file: String,
    pub line_start: u32,
    pub line_end: u32,
    pub language: Language,
    /// The code unit that implements this construct, when known
    /// (a graph node's function, a tool's function).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code_unit: Option<String>,
    /// Framework that defines the construct, e.g. `langgraph`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub framework: Option<String>,
}

/// Output of the static pass for one source tree.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct StaticGraph {
    /// Source root the file paths are relative to.
    pub root: String,
    pub nodes: Vec<StaticNode>,
    /// Static edges. `confidence` is 1.0 for edges resolved by the type-aware
    /// indexer or read from explicit framework calls, lower for syntactic
    /// guesses.
    pub edges: Vec<Edge>,
    /// Whether a SCIP index was used to resolve calls.
    pub scip: bool,
}

impl StaticGraph {
    pub fn node(&self, id: &str) -> Option<&StaticNode> {
        self.nodes.iter().find(|n| n.id == id)
    }
}

/// How one runtime step was linked to the static map.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StepMatch {
    pub run_id: TraceId,
    pub step_id: SpanId,
    pub step_kind: StepKind,
    pub step_name: String,
    /// Matched static node, or `None` for a runtime-only step.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub static_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub method: Option<MatchMethod>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub confidence: Option<f64>,
}

/// Whether a node or edge was seen in static analysis, at runtime, or both.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Coverage {
    /// Static and hit by at least one run.
    Hit,
    /// Static but never hit: a dead or untested path.
    Unhit,
    /// Seen at runtime with no static counterpart.
    RuntimeOnly,
}

/// A node of the forward graph: a static node, or a runtime-only node keyed by
/// `runtime:<step kind>:<name>`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ForwardNode {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub static_kind: Option<StaticNodeKind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step_kind: Option<StepKind>,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    pub coverage: Coverage,
    /// Steps matched to this node, over all runs.
    pub hits: u64,
    /// Runs with at least one hit.
    pub runs: u64,
    /// Summed step latency, for mean latency = total / hits.
    pub total_latency_nanos: u64,
}

/// An edge of the forward graph with counts aggregated over runs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ForwardEdge {
    pub kind: EdgeKind,
    pub from: String,
    pub to: String,
    pub coverage: Coverage,
    /// Times the edge was traversed, over all runs.
    pub count: u64,
    /// Runs that traversed it.
    pub runs: u64,
    /// Static confidence, for static edges.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub confidence: Option<f64>,
    /// Summed gap from the end of the source step to the start of the target
    /// step (route edges) or from parent start to child start (call edges).
    pub total_gap_nanos: u64,
}

/// The static map with runs laid over it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ForwardGraph {
    pub nodes: Vec<ForwardNode>,
    pub edges: Vec<ForwardEdge>,
    pub matches: Vec<StepMatch>,
    pub runs: Vec<TraceId>,
    /// Matched steps per method, for a quick view of how linkage was made.
    pub methods: BTreeMap<String, u64>,
}
