//! OTel GenAI semantic conventions: a hand-written agent trace with one agent,
//! two model calls, a tool call and a non-GenAI HTTP span.

use ariadne_trace_ingest::{build_run_graph, decode, flatten, ContentType};
use ariadne_trace_model::{EdgeKind, SourceSchema, StepKind};

const TRACE: &str = "5b8efff798038103d269b633813fc60c";

fn graph() -> ariadne_trace_model::RunGraph {
    let body = include_bytes!("fixtures/genai_semconv.json");
    let spans = flatten(&decode(body, ContentType::Json).unwrap());
    build_run_graph(TRACE, &spans)
}

#[test]
fn steps_are_classified_in_start_order() {
    let g = graph();
    let kinds: Vec<_> = g.steps.iter().map(|s| (s.name.as_str(), s.kind)).collect();
    assert_eq!(
        kinds,
        vec![
            ("invoke_agent weather", StepKind::Agent),
            ("chat gpt-5", StepKind::Llm),
            ("execute_tool get_weather", StepKind::Tool),
            ("chat gpt-5", StepKind::Llm),
        ]
    );
    assert!(g.steps.iter().all(|s| s.schema == SourceSchema::OtelGenAi));
}

#[test]
fn http_span_is_not_a_step() {
    let g = graph();
    assert!(g.step("1000000000000005").is_none());
}

#[test]
fn step_fields_are_normalised() {
    let g = graph();
    let llm = g.step("1000000000000002").unwrap();
    assert_eq!(llm.model.as_deref(), Some("gpt-5"));
    assert_eq!(llm.tokens.input, Some(120));
    assert_eq!(llm.tokens.output, Some(18));
    assert_eq!(llm.agent.as_deref(), Some("weather"));
    assert!(llm.attributes.contains_key("gen_ai.response.finish_reasons"));

    let tool = g.step("1000000000000003").unwrap();
    assert_eq!(tool.tool_name.as_deref(), Some("get_weather"));
    assert_eq!(tool.tool_call_id.as_deref(), Some("call_abc"));
    assert_eq!(tool.input.as_deref(), Some(r#"{"city":"Paris"}"#));
    assert_eq!(tool.output.as_deref(), Some(r#"{"temp_c":21,"sky":"sunny"}"#));
    let code = tool.code.as_ref().unwrap();
    assert_eq!((code.file.as_str(), code.line), ("agents/tools.py", Some(40)));

    let second = g.step("1000000000000004").unwrap();
    assert_eq!(second.model.as_deref(), Some("gpt-5-2026-08-01"), "response model wins");
    assert!(second.error);
}

#[test]
fn run_fields_come_from_root_and_resource() {
    let g = graph();
    assert_eq!(g.run.id, TRACE);
    assert_eq!(g.run.service.as_deref(), Some("weather-service"));
    assert_eq!(g.run.agent_version.as_deref(), Some("3f2a9c1"));
    assert_eq!(g.run.task_id.as_deref(), Some("task-17"));
    assert!(g.run.input.as_deref().unwrap().contains("Weather in Paris?"));
    assert!(g.run.final_output.as_deref().unwrap().contains("Sunny"));
    assert_eq!((g.run.start_unix_nano, g.run.end_unix_nano), (1000, 9000));
}

#[test]
fn agents_and_tools_are_collected() {
    let g = graph();
    assert_eq!(g.agents.len(), 1);
    let a = &g.agents[0];
    assert_eq!(a.id, "agent:weather");
    assert_eq!(a.framework.as_deref(), Some("custom"));
    assert_eq!(a.code.as_ref().unwrap().function.as_deref(), Some("run_weather"));
    // Two model names across its LLM steps, so no single model is claimed.
    assert_eq!(a.model, None);

    assert_eq!(g.tools.len(), 1);
    assert_eq!(g.tools[0].description.as_deref(), Some("Current weather for a city"));
}

#[test]
fn parent_and_follows_edges() {
    let g = graph();
    let children: Vec<_> = g.children("1000000000000001").iter().map(|s| s.id.clone()).collect();
    assert_eq!(children, vec!["1000000000000002", "1000000000000003", "1000000000000004"]);
    assert_eq!(g.edges_of(EdgeKind::Follows).count(), g.steps.len() - 1);
}

#[test]
fn partial_trace_treats_orphans_as_roots() {
    let body = include_bytes!("fixtures/genai_semconv.json");
    let spans: Vec<_> = flatten(&decode(body, ContentType::Json).unwrap())
        .into_iter()
        .filter(|s| s.span_id != "1000000000000001")
        .collect();
    let g = build_run_graph(TRACE, &spans);
    assert_eq!(g.steps.len(), 3);
    assert_eq!(g.edges_of(EdgeKind::ParentOf).count(), 0);
    assert_eq!(g.run.input, None);
}
