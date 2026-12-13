//! Internal graph model for the agent evaluation engine.
//!
//! One property graph holds static code nodes, runtime steps and evaluation
//! results, so the forward graph, reverse trace and scores are all queries over
//! the same data. This crate defines the node and edge types; storage lives
//! elsewhere.
//!
//! Step 2 adds the static code map and the forward graph ([`StaticGraph`],
//! [`ForwardGraph`]) and the `INSTANCE_OF` link from steps to static nodes.
//!
//! Step 3 adds data-flow `FEEDS` edges, per-step [`Score`]s and ranked
//! [`Verdict`]s (crates `ariadne-trace-reverse` and `ariadne-trace-blame`).
//!
//! Step 1 of the build populates [`Run`], [`Step`], [`AgentDef`], [`ToolDef`] and
//! the runtime edges [`EdgeKind::ParentOf`] and [`EdgeKind::Follows`]. The other
//! types are defined now so later steps (static pass, blame, scoring) extend
//! rather than reshape the model.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

mod forward;
pub use forward::{
    Coverage, ForwardEdge, ForwardGraph, ForwardNode, StaticGraph, StaticNode, StaticNodeKind, StepMatch,
};

/// Hex-encoded 16-byte trace id. One OTel trace maps to one [`Run`].
pub type TraceId = String;
/// Hex-encoded 8-byte span id.
pub type SpanId = String;

/// Which telemetry convention a span was read from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceSchema {
    /// OpenTelemetry GenAI semantic conventions (`gen_ai.*`).
    OtelGenAi,
    /// OpenInference (`openinference.span.kind`, `llm.*`, `tool.*`).
    OpenInference,
}

/// A source location, as injected by an adapter or resolved by the static pass.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CodeLocation {
    pub file: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub function: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
}

/// A function, class or module found by static analysis (step 2).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CodeUnit {
    pub id: String,
    pub kind: CodeUnitKind,
    pub file: String,
    pub line_start: u32,
    pub line_end: u32,
    pub language: Language,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CodeUnitKind {
    Function,
    Class,
    Module,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Language {
    Python,
    TypeScript,
}

/// An agent definition, observed at runtime or found in source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentDef {
    /// Stable id: `agent:<name>`.
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub framework: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<CodeLocation>,
}

/// A tool definition, observed at runtime or found in source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolDef {
    /// Stable id: `tool:<name>`.
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<CodeLocation>,
}

/// Outcome of a run, when known.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Pass,
    Fail,
    Unknown,
}

/// One execution of an agent on one task. Maps to one OTel trace.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Run {
    pub id: TraceId,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service: Option<String>,
    /// Git SHA of the agent under test, from resource attribute `ariadne.agent.version`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub final_output: Option<String>,
    pub outcome: Outcome,
    pub start_unix_nano: u64,
    pub end_unix_nano: u64,
}

/// What a step did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepKind {
    /// A model call.
    Llm,
    /// A tool execution.
    Tool,
    /// An agent invocation (an LLM-driven loop).
    Agent,
    /// An application-defined workflow or graph invocation.
    Workflow,
    /// One node of a workflow graph (e.g. a LangGraph node).
    Node,
    /// Control passed from one agent to another.
    Handoff,
    /// A retrieval, rerank or embedding call.
    Retrieval,
    /// A memory read or write.
    Memory,
    /// An input or output moderation check.
    Guardrail,
    /// A planning step.
    Plan,
    /// A user function an adapter stamped with its code location that is not
    /// a node of its own, such as a LangGraph conditional-edge router.
    Function,
    /// A recognised GenAI span that fits none of the above.
    Other,
}

/// Token usage for a step.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tokens {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<u64>,
}

impl Tokens {
    pub fn is_empty(&self) -> bool {
        self.input.is_none() && self.output.is_none()
    }
}

/// One runtime step. Built from one span.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Step {
    /// The span id; unique within a run.
    pub id: SpanId,
    pub run_id: TraceId,
    pub kind: StepKind,
    pub name: String,
    pub schema: SourceSchema,
    /// Agent this step ran under: its own name for agent steps, otherwise the
    /// nearest agent ancestor.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    /// Tool-call id, the strongest key for linking an LLM's request to the tool
    /// step that served it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    #[serde(default, skip_serializing_if = "Tokens::is_empty")]
    pub tokens: Tokens,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    pub start_unix_nano: u64,
    pub end_unix_nano: u64,
    pub error: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<CodeLocation>,
    /// Attributes not mapped to a field above, kept for evaluators and debugging.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub attributes: BTreeMap<String, serde_json::Value>,
}

impl Step {
    pub fn latency_nanos(&self) -> u64 {
        self.end_unix_nano.saturating_sub(self.start_unix_nano)
    }
}

/// A score from one evaluator for a step or a run (step 3).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Score {
    pub id: String,
    pub target: ScoreTarget,
    pub evaluator: String,
    pub value: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rationale: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "id", rename_all = "snake_case")]
pub enum ScoreTarget {
    Step(SpanId),
    /// One agent within one run: `<run id>/<agent name>`.
    Agent(String),
    Run(TraceId),
}

/// A ranked root-cause verdict for one run (step 3). A failure can have more
/// than one valid cause, so this is a ranked set, best first, not one answer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Verdict {
    pub id: String,
    pub run_id: TraceId,
    pub suspects: Vec<Suspect>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Suspect {
    pub step_id: SpanId,
    /// Agent the step ran under, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// Combined score in [0, 1].
    pub confidence: f64,
    /// Each blame signal's own value in [0, 1], keyed by signal name
    /// (`judge`, `spectrum`, `rules`, later `counterfactual`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub signals: BTreeMap<String, f64>,
    pub evidence: Vec<String>,
}

/// Edge types. Static edges come from the code map; runtime edges from traces.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum EdgeKind {
    // Static
    Calls,
    MayHandoffTo,
    MayRouteTo,
    UsesTool,
    DefinedIn,
    // Runtime
    /// Span tree, restricted to steps.
    ParentOf,
    /// Time order of steps within a run.
    Follows,
    /// Data flow: the target's input contains content produced by the source.
    Feeds,
    /// Runtime step to its static node.
    InstanceOf,
}

/// How a FEEDS or INSTANCE_OF edge was matched (step 2 and 3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MatchMethod {
    ExplicitId,
    RegisteredName,
    CodeLocation,
    TextOverlap,
    Embedding,
    Signature,
    /// A router's output names the step that ran next (control dependency).
    Routing,
    /// A container step's output repeats what a step inside it produced.
    Containment,
    /// An LLM handoff audit found the target relied on the source.
    Audit,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Edge {
    pub kind: EdgeKind,
    pub from: String,
    pub to: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub method: Option<MatchMethod>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub confidence: Option<f64>,
}

impl Edge {
    pub fn new(kind: EdgeKind, from: impl Into<String>, to: impl Into<String>) -> Self {
        Self { kind, from: from.into(), to: to.into(), method: None, confidence: None }
    }
}

/// Everything known about one run: the run, its steps, the agents and tools
/// observed in it, and the runtime edges between steps.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunGraph {
    pub run: Run,
    /// Steps in start-time order.
    pub steps: Vec<Step>,
    pub agents: Vec<AgentDef>,
    pub tools: Vec<ToolDef>,
    pub edges: Vec<Edge>,
}

impl RunGraph {
    pub fn step(&self, id: &str) -> Option<&Step> {
        self.steps.iter().find(|s| s.id == id)
    }

    pub fn edges_of(&self, kind: EdgeKind) -> impl Iterator<Item = &Edge> {
        self.edges.iter().filter(move |e| e.kind == kind)
    }

    /// Children of `step_id` in the step tree.
    pub fn children(&self, step_id: &str) -> Vec<&Step> {
        self.edges_of(EdgeKind::ParentOf)
            .filter(|e| e.from == step_id)
            .filter_map(|e| self.step(&e.to))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edge_kind_serialises_as_spec_names() {
        let s = serde_json::to_string(&EdgeKind::MayHandoffTo).unwrap();
        assert_eq!(s, "\"MAY_HANDOFF_TO\"");
        let s = serde_json::to_string(&EdgeKind::ParentOf).unwrap();
        assert_eq!(s, "\"PARENT_OF\"");
    }

    #[test]
    fn score_target_round_trips() {
        let t = ScoreTarget::Step("abc".into());
        let s = serde_json::to_string(&t).unwrap();
        assert_eq!(s, r#"{"type":"step","id":"abc"}"#);
        assert_eq!(serde_json::from_str::<ScoreTarget>(&s).unwrap(), t);
    }
}
