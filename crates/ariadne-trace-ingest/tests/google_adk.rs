//! Google ADK: real traces of the ADK reference agent (adapters/adk), captured
//! with its scripts/capture_fixture.py in both span sources:
//!
//! - `adk_native.pb`: ADK's own OTel GenAI spans (`invoke_workflow`,
//!   `invoke_agent`, `generate_content`, `execute_tool`) with message content on.
//! - `adk_openinference.pb`: the OpenInference Google ADK instrumentor
//!   (`invocation`, `agent_run`, `call_llm`, `execute_tool`), whose model and
//!   tool spans carry both schemas.
//!
//! Both must give the same step tree.

use ariadne_trace_ingest::{build_run_graph, decode, flatten, ContentType};
use ariadne_trace_model::{EdgeKind, RunGraph, SourceSchema, Step, StepKind};

fn graph(body: &[u8]) -> RunGraph {
    let spans = flatten(&decode(body, ContentType::Protobuf).unwrap());
    let trace = spans[0].trace_id.clone();
    assert!(spans.iter().all(|s| s.trace_id == trace), "fixture holds one run");
    build_run_graph(&trace, &spans)
}

fn native() -> RunGraph {
    graph(include_bytes!("fixtures/adk_native.pb"))
}

fn openinference() -> RunGraph {
    graph(include_bytes!("fixtures/adk_openinference.pb"))
}

fn parent<'a>(g: &'a RunGraph, step: &Step) -> Option<&'a Step> {
    g.edges_of(EdgeKind::ParentOf).find(|e| e.to == step.id).and_then(|e| g.step(&e.from))
}

/// `(depth, kind, agent, model or tool)` per step, a shape both sources share.
fn shape(g: &RunGraph) -> Vec<(usize, StepKind, Option<&str>, Option<&str>)> {
    g.steps
        .iter()
        .map(|s| {
            let mut depth = 0;
            let mut cur = parent(g, s);
            while let Some(p) = cur {
                depth += 1;
                cur = parent(g, p);
            }
            (depth, s.kind, s.agent.as_deref(), s.model.as_deref().or(s.tool_name.as_deref()))
        })
        .collect()
}

#[test]
fn native_and_openinference_give_the_same_step_tree() {
    use StepKind::*;
    let want = vec![
        (0, Workflow, None, None),
        (1, Agent, Some("coordinator"), None),
        (2, Llm, Some("coordinator"), Some("scripted-coordinator")),
        (2, Tool, Some("coordinator"), Some("transfer_to_agent")),
        (1, Agent, Some("research_pipeline"), None),
        (2, Agent, Some("researcher"), None),
        (3, Llm, Some("researcher"), Some("scripted-planner")),
        (3, Tool, Some("researcher"), Some("search_docs")),
        (3, Llm, Some("researcher"), Some("scripted-planner")),
        (3, Tool, Some("researcher"), Some("calculator")),
        (3, Llm, Some("researcher"), Some("scripted-planner")),
        (2, Agent, Some("writer"), None),
        (3, Llm, Some("writer"), Some("scripted-writer")),
    ];
    assert_eq!(shape(&native()), want);
    assert_eq!(shape(&openinference()), want);
}

#[test]
fn native_spans_are_genai_and_named_by_operation() {
    let g = native();
    assert!(g.steps.iter().all(|s| s.schema == SourceSchema::OtelGenAi));
    assert_eq!(g.steps[0].name, "invoke_workflow coordinator");
    assert_eq!(g.steps[0].attributes["gen_ai.workflow.name"], "coordinator");
    assert_eq!(g.steps[1].name, "invoke_agent coordinator");
    assert_eq!(g.steps[2].name, "generate_content scripted-coordinator");
}

#[test]
fn openinference_agents_are_openinference_and_model_calls_genai() {
    let g = openinference();
    assert_eq!(g.steps[0].name, "invocation [adk-reference-agent]");
    for s in &g.steps {
        let want = match s.kind {
            // `call_llm` and `execute_tool` carry gen_ai.* as well, and GenAI wins.
            StepKind::Llm | StepKind::Tool => SourceSchema::OtelGenAi,
            _ => SourceSchema::OpenInference,
        };
        assert_eq!(s.schema, want, "{}", s.name);
    }
    // Inputs and outputs fall back to OpenInference's input.value / output.value.
    let llm = g.steps.iter().find(|s| s.kind == StepKind::Llm).unwrap();
    assert!(llm.input.as_deref().unwrap().contains("17% of the 2025 revenue"));
    assert_eq!(llm.tokens.input, Some(7));
}

#[test]
fn run_input_and_answer_are_plain_text_in_both_sources() {
    for g in [native(), openinference()] {
        assert_eq!(g.run.input.as_deref(), Some("What is 17% of the 2025 revenue?"));
        assert_eq!(
            g.run.final_output.as_deref(),
            Some("The answer is 714000.0 USD (source: Annual report: 2025 revenue was 4,200,000 USD, up 12% on 2024.)")
        );
        assert_eq!(g.run.service.as_deref(), Some("adk-reference-agent"));
        assert_eq!(g.run.agent_version.as_deref(), Some("fixture"));
    }
}

#[test]
fn tools_carry_call_ids_io_and_code_locations() {
    for g in [native(), openinference()] {
        let tools: Vec<_> = g.steps.iter().filter(|s| s.kind == StepKind::Tool).collect();
        let ids: Vec<_> = tools.iter().map(|t| t.tool_call_id.as_deref().unwrap()).collect();
        assert_eq!(ids, ["call_transfer_to_agent_0", "call_search_docs_0", "call_calculator_1"]);
        let calc = tools[2];
        assert_eq!(calc.input.as_deref(), Some(r#"{"expression": "4200000 * 0.17"}"#));
        assert!(calc.output.as_deref().unwrap().contains("714000.0"));
        let code = calc.code.as_ref().unwrap();
        assert_eq!(code.file, "reference_agent/agent.py");
        assert_eq!(code.function.as_deref(), Some("calculator"));
        // The model call that requested each tool names its call id. ADK keeps
        // that model span open while the tool runs, so it started earlier but
        // has not ended.
        for t in &tools {
            let id = t.tool_call_id.as_deref().unwrap();
            let llm = g
                .steps
                .iter()
                .find(|s| s.kind == StepKind::Llm && s.output.as_deref().is_some_and(|o| o.contains(id)))
                .unwrap();
            assert!(llm.start_unix_nano < t.start_unix_nano && llm.end_unix_nano >= t.end_unix_nano);
        }
    }
}

#[test]
fn agents_and_tools_are_collected_with_framework_and_model() {
    for g in [native(), openinference()] {
        let agents: Vec<_> =
            g.agents.iter().map(|a| (a.name.as_str(), a.framework.as_deref(), a.model.as_deref())).collect();
        assert_eq!(
            agents,
            [
                ("coordinator", Some("google-adk"), Some("scripted-coordinator")),
                ("research_pipeline", Some("google-adk"), None),
                ("researcher", Some("google-adk"), Some("scripted-planner")),
                ("writer", Some("google-adk"), Some("scripted-writer")),
            ]
        );
        let tools: Vec<_> = g.tools.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(tools, ["calculator", "search_docs", "transfer_to_agent"]);
        assert!(g.tools[0].description.as_deref().unwrap().starts_with("Evaluate a basic arithmetic"));
    }
}

// --- ADK 2: graph Workflow, MCP toolset, A2A remote agent --------------------
//
// `adk2_workflow_*.pb` come from the workflow app (reference_agent/workflow_app.py):
// a `Workflow` whose `classify` function node routes to the `analyst` agent
// (an MCP tool and a function tool), then `fact_checker`, a `RemoteA2aAgent`
// whose served agent's spans join the trace through the adapter's
// traceparent helpers, then `reporter`.

fn adk2_native() -> RunGraph {
    graph(include_bytes!("fixtures/adk2_workflow_native.pb"))
}

fn adk2_openinference() -> RunGraph {
    graph(include_bytes!("fixtures/adk2_workflow_openinference.pb"))
}

#[test]
fn adk2_workflow_step_tree_in_both_sources() {
    use StepKind::*;
    let body = vec![
        (Node, None, None),
        (Agent, Some("analyst"), None),
        (Llm, Some("analyst"), Some("scripted-analyst")),
        (Tool, Some("analyst"), Some("find_passage")),
        (Llm, Some("analyst"), Some("scripted-analyst")),
        (Tool, Some("analyst"), Some("arithmetic")),
        (Llm, Some("analyst"), Some("scripted-analyst")),
        (Agent, Some("fact_checker"), None),
        // The served agent's run, inside the caller's trace.
        (Workflow, Some("fact_checker"), None),
        (Agent, Some("checker"), None),
        (Llm, Some("checker"), Some("scripted-checker")),
        (Agent, Some("reporter"), None),
        (Llm, Some("reporter"), Some("scripted-reporter")),
    ];
    let strip = |g: &RunGraph, skip: usize| -> Vec<(StepKind, Option<String>, Option<String>)> {
        shape(g)
            .into_iter()
            .skip(skip)
            .map(|(_, k, a, m)| (k, a.map(str::to_string), m.map(str::to_string)))
            .collect()
    };
    let want: Vec<_> =
        body.iter().map(|(k, a, m)| (*k, a.map(str::to_string), m.map(str::to_string))).collect();
    // Native: `invoke_workflow research_workflow` is the root.
    let n = adk2_native();
    assert_eq!(n.steps[0].name, "invoke_workflow research_workflow");
    assert_eq!(strip(&n, 1), want);
    // OpenInference: its runner span wraps ADK's own workflow span.
    let o = adk2_openinference();
    assert_eq!((o.steps[0].kind, o.steps[1].kind), (Workflow, Workflow));
    assert_eq!(o.steps[1].name, "invoke_workflow research_workflow");
    assert_eq!(strip(&o, 2), want);
}

#[test]
fn adk2_function_nodes_are_node_steps_with_code_locations() {
    for g in [adk2_native(), adk2_openinference()] {
        let classify = g.steps.iter().find(|s| s.name == "invoke_node classify").unwrap();
        assert_eq!(classify.kind, StepKind::Node);
        let code = classify.code.as_ref().unwrap();
        assert_eq!(
            (code.file.as_str(), code.function.as_deref()),
            ("reference_agent/workflow_app.py", Some("classify"))
        );
    }
}

#[test]
fn adk2_remote_agent_runs_under_the_caller() {
    for g in [adk2_native(), adk2_openinference()] {
        let remote = g
            .steps
            .iter()
            .find(|s| s.kind == StepKind::Agent && s.agent.as_deref() == Some("fact_checker"))
            .unwrap();
        let served: Vec<_> = g.children(&remote.id).iter().map(|s| (s.kind, s.name.clone())).collect();
        assert_eq!(served.len(), 1);
        assert_eq!(served[0].0, StepKind::Workflow);
        assert!(served[0].1.contains("checker"), "{served:?}");
        assert_eq!(g.edges_of(EdgeKind::ParentOf).count(), g.steps.len() - 1, "one tree");
    }
}

#[test]
fn adk2_mcp_tool_steps_keep_their_tool_type_and_io() {
    let g = adk2_native();
    let t = g.steps.iter().find(|s| s.tool_name.as_deref() == Some("find_passage")).unwrap();
    assert_eq!(t.attributes["gen_ai.tool.type"], "McpTool");
    assert_eq!(t.tool_call_id.as_deref(), Some("call_find_passage_0"));
    assert_eq!(t.input.as_deref(), Some(r#"{"query": "revenue"}"#));
    assert!(t.output.as_deref().unwrap().contains("4,200,000 USD"));
    for g in [adk2_native(), adk2_openinference()] {
        assert_eq!(g.run.input.as_deref(), Some("What is 17% of the 2025 revenue?"));
        assert!(g.run.final_output.as_deref().unwrap().starts_with("The answer is 714000.0 USD"));
    }
}
