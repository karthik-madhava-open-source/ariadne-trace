//! OpenInference: a real trace of the LangGraph reference agent
//! (adapters/langgraph), captured with scripts/capture_fixture.py.

use ariadne_trace_ingest::{build_run_graph, decode, flatten, ContentType};
use ariadne_trace_model::{EdgeKind, RunGraph, SourceSchema, Step, StepKind};

fn graph() -> RunGraph {
    let body = include_bytes!("fixtures/openinference_langgraph.pb");
    let spans = flatten(&decode(body, ContentType::Protobuf).unwrap());
    let trace = spans[0].trace_id.clone();
    assert!(spans.iter().all(|s| s.trace_id == trace), "fixture holds one run");
    build_run_graph(&trace, &spans)
}

fn parent<'a>(g: &'a RunGraph, step: &Step) -> Option<&'a Step> {
    g.edges_of(EdgeKind::ParentOf).find(|e| e.to == step.id).and_then(|e| g.step(&e.from))
}

#[test]
fn step_sequence_matches_the_graph() {
    let g = graph();
    use StepKind::*;
    let got: Vec<_> = g.steps.iter().map(|s| (s.kind, s.name.as_str())).collect();
    let want = vec![
        (Workflow, "LangGraph"),
        (Node, "planner"),
        (Llm, "ScriptedChatModel"),
        (Function, "route_after_planner"),
        (Node, "tools"),
        (Tool, "search_docs"),
        (Node, "planner"),
        (Llm, "ScriptedChatModel"),
        (Function, "route_after_planner"),
        (Node, "tools"),
        (Tool, "calculator"),
        (Node, "planner"),
        (Llm, "ScriptedChatModel"),
        (Function, "route_after_planner"),
        (Node, "writer"),
        (Llm, "ScriptedChatModel"),
    ];
    assert_eq!(got, want);
    assert!(g.steps.iter().all(|s| s.schema == SourceSchema::OpenInference));
}

#[test]
fn step_tree_nests_calls_under_their_node() {
    let g = graph();
    for s in &g.steps {
        let p = parent(&g, s).map(|p| (p.kind, p.name.as_str()));
        match s.kind {
            StepKind::Workflow => assert_eq!(p, None),
            StepKind::Node => assert_eq!(p, Some((StepKind::Workflow, "LangGraph"))),
            StepKind::Llm | StepKind::Function => {
                assert!(matches!(p, Some((StepKind::Node, "planner" | "writer"))), "{} under {p:?}", s.name)
            }
            StepKind::Tool => assert_eq!(p, Some((StepKind::Node, "tools"))),
            k => panic!("unexpected kind {k:?}"),
        }
    }
}

#[test]
fn adapter_code_locations_reach_steps_and_tools() {
    let g = graph();
    let planner = g.steps.iter().find(|s| s.name == "planner").unwrap();
    let code = planner.code.as_ref().unwrap();
    assert_eq!(code.file, "reference_agent/agent.py");
    assert_eq!(code.function.as_deref(), Some("planner"));
    assert!(code.line.is_some());

    // ToolNode is framework code; the adapter does not stamp it.
    assert!(g.steps.iter().filter(|s| s.name == "tools").all(|s| s.code.is_none()));

    let names: Vec<_> = g.tools.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, vec!["calculator", "search_docs"]);
    assert!(g.tools.iter().all(|t| t.code.is_some() && t.description.is_some()));
}

#[test]
fn llm_and_tool_fields() {
    let g = graph();
    let llms: Vec<_> = g.steps.iter().filter(|s| s.kind == StepKind::Llm).collect();
    assert_eq!(llms[0].model.as_deref(), Some("scripted-planner"));
    assert_eq!(llms[3].model.as_deref(), Some("scripted-writer"));
    assert!(llms.iter().all(|s| s.tokens.input.is_some() && s.tokens.output.is_some()));

    let tools: Vec<_> = g.steps.iter().filter(|s| s.kind == StepKind::Tool).collect();
    assert_eq!(tools[0].tool_call_id.as_deref(), Some("call_search_docs_0"));
    assert_eq!(tools[1].tool_call_id.as_deref(), Some("call_calculator_1"));
    assert!(tools[1].output.as_deref().unwrap().contains("714000"));
}

#[test]
fn run_fields() {
    let g = graph();
    assert_eq!(g.run.service.as_deref(), Some("langgraph-reference-agent"));
    assert_eq!(g.run.agent_version.as_deref(), Some("fixture"));
    assert!(g.run.input.as_deref().unwrap().contains("17% of the 2025 revenue"));
    assert!(g.run.final_output.as_deref().unwrap().contains("The answer is 714000.0 USD"));
    // A plain graph has no agent steps, and no agent is invented for it.
    assert!(g.agents.is_empty());
    assert!(g.steps.iter().all(|s| s.agent.is_none()));
}
