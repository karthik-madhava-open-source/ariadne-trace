//! Reverse trace of the Google ADK reference agent (adapters/adk), from both
//! span sources. ADK keeps a model's span open while its tools run, and the
//! agent a `transfer_to_agent` hands off to runs as a sibling, not a child.

use ariadne_trace_ingest::{build_run_graph, decode, flatten, ContentType};
use ariadne_trace_model::{MatchMethod, RunGraph, StepKind};
use ariadne_trace_reverse::path::trace_run;
use ariadne_trace_reverse::{DataflowConfig, PathConfig};

fn run(bytes: &[u8]) -> RunGraph {
    let spans = flatten(&decode(bytes, ContentType::Protobuf).unwrap());
    build_run_graph(&spans[0].trace_id, &spans)
}

fn check(g: &RunGraph) {
    let (feeds, path) = trace_run(g, &DataflowConfig::default(), PathConfig::default());
    let p = path.unwrap();
    let step = |id: &str| g.step(id).unwrap();
    assert_eq!(step(&p.target).agent.as_deref(), Some("writer"));
    assert!(p.pruned.is_empty(), "pruned: {:?}", p.pruned);
    let kinds: Vec<(StepKind, Option<&str>)> =
        p.steps.iter().map(|id| (step(id).kind, step(id).agent.as_deref())).collect();
    assert_eq!(
        kinds,
        vec![
            (StepKind::Llm, Some("coordinator")),
            (StepKind::Tool, Some("coordinator")),
            (StepKind::Llm, Some("researcher")),
            (StepKind::Tool, Some("researcher")),
            (StepKind::Llm, Some("researcher")),
            (StepKind::Tool, Some("researcher")),
            (StepKind::Llm, Some("researcher")),
            (StepKind::Llm, Some("writer")),
        ]
    );
    // Each tool is linked to the model call that requested it, though the
    // model's span was still open when the tool ran.
    let tools: Vec<&str> =
        p.steps.iter().map(String::as_str).filter(|id| step(id).kind == StepKind::Tool).collect();
    for t in &tools {
        assert!(
            feeds.iter().any(|e| e.to == *t
                && e.method == Some(MatchMethod::ExplicitId)
                && step(&e.from).kind == StepKind::Llm),
            "no requester for {}",
            step(t).name
        );
    }
    // The hand-off routes to the research pipeline agent.
    assert!(feeds.iter().any(|e| e.method == Some(MatchMethod::Routing)
        && step(&e.from).tool_name.as_deref() == Some("transfer_to_agent")
        && step(&e.to).agent.as_deref() == Some("research_pipeline")));
}

#[test]
fn native_adk_spans() {
    check(&run(include_bytes!("../../ariadne-trace-ingest/tests/fixtures/adk_native.pb")));
}

#[test]
fn openinference_adk_spans() {
    check(&run(include_bytes!("../../ariadne-trace-ingest/tests/fixtures/adk_openinference.pb")));
}
