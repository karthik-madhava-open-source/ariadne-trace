//! Cases the reference agent does not exercise: name clashes between graphs,
//! stale code locations and tools the static pass cannot see.

use ariadne_trace_forward::metrics::{evaluate, LabelRule, Labels};
use ariadne_trace_forward::{build_forward_graph, MatchConfig};
use ariadne_trace_model::{
    CodeLocation, Coverage, Edge, EdgeKind, MatchMethod, Outcome, Run, RunGraph, SourceSchema, StaticGraph,
    Step, StepKind, Tokens,
};
use ariadne_trace_static::{analyze, python};

const SRC: &str = r#"
from langgraph.graph import START, END, StateGraph
from langchain_core.tools import tool

@tool
def lookup(q: str) -> str:
    return q

def planner(state):
    return state

def critic(state):
    return state

def summarise(state):
    return state

def research_graph():
    g = StateGraph(dict)
    g.add_node("planner", planner)
    g.add_node("critic", critic)
    g.add_edge(START, "planner")
    g.add_edge("planner", "critic")
    g.add_edge("critic", END)
    return g.compile()

def summary_graph():
    g = StateGraph(dict)
    g.add_node("planner", planner)
    g.add_node("summarise", summarise)
    g.add_edge(START, "planner")
    g.add_edge("planner", "summarise")
    return g.compile()
"#;

fn static_graph() -> StaticGraph {
    analyze(".", &[python::parse("app.py", SRC)], None)
}

struct Builder {
    steps: Vec<Step>,
    edges: Vec<Edge>,
}

impl Builder {
    fn new() -> Self {
        Self { steps: Vec::new(), edges: Vec::new() }
    }

    fn step(&mut self, parent: Option<&str>, kind: StepKind, name: &str) -> &mut Step {
        let id = format!("s{}", self.steps.len());
        let t = self.steps.len() as u64 * 10;
        if let Some(p) = parent {
            self.edges.push(Edge::new(EdgeKind::ParentOf, p, id.clone()));
        }
        self.steps.push(Step {
            id,
            run_id: "r1".into(),
            kind,
            name: name.into(),
            schema: SourceSchema::OpenInference,
            agent: None,
            model: None,
            tool_name: (kind == StepKind::Tool).then(|| name.to_string()),
            tool_call_id: None,
            input: None,
            output: None,
            tokens: Tokens::default(),
            cost_usd: None,
            start_unix_nano: t,
            end_unix_nano: t + 5,
            error: false,
            code: None,
            attributes: Default::default(),
        });
        self.steps.last_mut().unwrap()
    }

    fn build(self) -> RunGraph {
        RunGraph {
            run: Run {
                id: "r1".into(),
                service: None,
                agent_version: None,
                task_id: None,
                input: None,
                final_output: None,
                outcome: Outcome::Unknown,
                start_unix_nano: 0,
                end_unix_nano: 1000,
            },
            steps: self.steps,
            agents: vec![],
            tools: vec![],
            edges: self.edges,
        }
    }
}

#[test]
fn same_named_graphs_are_told_apart_by_their_nodes() {
    let mut b = Builder::new();
    b.step(None, StepKind::Workflow, "LangGraph");
    b.step(Some("s0"), StepKind::Node, "planner");
    b.step(Some("s0"), StepKind::Node, "summarise");
    let fg = build_forward_graph(&static_graph(), &[b.build()], MatchConfig::ALL);
    let got: Vec<_> = fg.matches.iter().map(|m| m.static_id.as_deref().unwrap()).collect();
    assert_eq!(got, ["graph:summary_graph", "node:summary_graph/planner", "node:summary_graph/summarise"]);
    let e = fg
        .edges
        .iter()
        .find(|e| e.from == "node:summary_graph/planner" && e.to == "node:summary_graph/summarise")
        .unwrap();
    assert_eq!(e.count, 1);
    // The other graph's planner was not hit.
    let other = fg.nodes.iter().find(|n| n.id == "node:research_graph/planner").unwrap();
    assert_eq!(other.coverage, Coverage::Unhit);
}

#[test]
fn a_stale_code_location_does_not_link_to_the_wrong_function() {
    let mut b = Builder::new();
    // Says `critic` but the line now falls inside `planner` (code moved).
    b.step(None, StepKind::Function, "critic").code =
        Some(CodeLocation { file: "app.py".into(), function: Some("critic".into()), line: Some(10) });
    let fg = build_forward_graph(&static_graph(), &[b.build()], MatchConfig::ALL);
    let m = &fg.matches[0];
    assert_ne!(m.static_id.as_deref(), Some("fn:app.py:planner"));
    // The name still finds it, at signature confidence.
    assert_eq!(m.static_id.as_deref(), Some("fn:app.py:critic"));
    assert_eq!(m.method, Some(MatchMethod::Signature));
}

#[test]
fn a_dynamic_tool_stays_runtime_only_and_scores_as_a_true_negative() {
    let mut b = Builder::new();
    b.step(None, StepKind::Workflow, "LangGraph");
    b.step(Some("s0"), StepKind::Node, "planner");
    b.step(Some("s1"), StepKind::Tool, "lookup");
    b.step(Some("s1"), StepKind::Tool, "generated_tool_7");
    b.step(Some("s0"), StepKind::Node, "critic");
    let run = b.build();
    let fg = build_forward_graph(&static_graph(), std::slice::from_ref(&run), MatchConfig::ALL);
    let dynamic = fg.nodes.iter().find(|n| n.id == "runtime:tool:generated_tool_7").unwrap();
    assert_eq!(dynamic.coverage, Coverage::RuntimeOnly);
    let e = fg.edges.iter().find(|e| e.to == "runtime:tool:generated_tool_7").unwrap();
    assert_eq!(
        (e.kind, e.from.as_str(), e.coverage),
        (EdgeKind::Calls, "node:research_graph/planner", Coverage::RuntimeOnly)
    );
    // `planner` never calls `lookup` in source, so that call is runtime-only too.
    assert!(fg.edges.iter().any(|e| e.to == "tool:lookup" && e.coverage == Coverage::RuntimeOnly));

    let rule = |kind, name: &str, expected: Option<&str>| LabelRule {
        kind,
        name: name.into(),
        model: None,
        expected: expected.map(str::to_string),
    };
    let labels = Labels {
        agent: "adversarial".into(),
        rules: vec![
            rule(StepKind::Workflow, "LangGraph", Some("graph:research_graph")),
            rule(StepKind::Node, "planner", Some("node:research_graph/planner")),
            rule(StepKind::Node, "critic", Some("node:research_graph/critic")),
            rule(StepKind::Tool, "lookup", Some("tool:lookup")),
            rule(StepKind::Tool, "generated_tool_7", None),
        ],
    };
    let m = evaluate(&[run], &fg.matches, &labels);
    assert_eq!((m.overall.tp, m.overall.tn, m.overall.fp, m.overall.fn_), (4, 1, 0, 0));
}
