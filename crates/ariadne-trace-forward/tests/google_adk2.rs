//! Forward graph of the ADK 2 workflow reference app
//! (adapters/adk/reference_agent/workflow_app.py): a graph `Workflow` with a
//! routing function node, an analyst that uses an MCP toolset, a remote A2A
//! fact checker served by fact_checker.py, and a reporter. Three captured runs:
//! the revenue question in both span sources and an off-topic question
//! (native) that the router declines.

use std::path::Path;

use ariadne_trace_forward::metrics::{evaluate, Labels};
use ariadne_trace_forward::{build_forward_graph, MatchConfig};
use ariadne_trace_ingest::{build_run_graph, decode, flatten, ContentType};
use ariadne_trace_model::{Coverage, EdgeKind, ForwardGraph, RunGraph, StaticGraph};
use ariadne_trace_static::{analyze_dir, ScipIndex};

fn root() -> &'static Path {
    Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../adapters/adk"))
}

fn static_graph() -> StaticGraph {
    let index = ScipIndex::from_bytes(include_bytes!("fixtures/adk_reference_agent.scip")).unwrap();
    analyze_dir(root(), Some(&index)).unwrap()
}

fn run(bytes: &[u8]) -> RunGraph {
    let spans = flatten(&decode(bytes, ContentType::Protobuf).unwrap());
    build_run_graph(&spans[0].trace_id, &spans)
}

/// Native revenue, OpenInference revenue, native declined.
fn runs() -> Vec<RunGraph> {
    vec![
        run(include_bytes!("../../ariadne-trace-ingest/tests/fixtures/adk2_workflow_native.pb")),
        run(include_bytes!("../../ariadne-trace-ingest/tests/fixtures/adk2_workflow_openinference.pb")),
        run(include_bytes!("fixtures/adk2_workflow_declined_native.pb")),
    ]
}

fn labels() -> Labels {
    serde_json::from_slice(&std::fs::read(root().join("reference_agent/workflow_match_labels.json")).unwrap())
        .unwrap()
}

fn edge<'a>(
    fg: &'a ForwardGraph,
    kind: EdgeKind,
    from: &str,
    to: &str,
) -> &'a ariadne_trace_model::ForwardEdge {
    fg.edges
        .iter()
        .find(|e| e.kind == kind && e.from == from && e.to == to)
        .unwrap_or_else(|| panic!("no edge {from} -> {to}"))
}

fn coverage(fg: &ForwardGraph, id: &str) -> Coverage {
    fg.nodes.iter().find(|n| n.id == id).unwrap_or_else(|| panic!("no node {id}")).coverage
}

const NODE: &str = "node:research_workflow/";

#[test]
fn static_pass_finds_the_workflow_its_nodes_and_routes() {
    let sg = static_graph();
    let node = |id: &str| sg.node(id).unwrap_or_else(|| panic!("no node {id}"));
    assert!(node("graph:research_workflow").kind == ariadne_trace_model::StaticNodeKind::Graph);
    for (member, unit) in [
        ("classify", "fn:reference_agent/workflow_app.py:classify"),
        ("decline", "fn:reference_agent/workflow_app.py:decline"),
        ("analyst", "agent:analyst"),
        ("fact_checker", "agent:fact_checker"),
        ("reporter", "agent:reporter"),
    ] {
        assert_eq!(node(&format!("{NODE}{member}")).code_unit.as_deref(), Some(unit), "{member}");
    }
    let routes = sg
        .edges
        .iter()
        .filter(|e| e.kind == EdgeKind::MayRouteTo && e.from.starts_with(NODE))
        .map(|e| (e.from.trim_start_matches(NODE), e.to.trim_start_matches(NODE)))
        .collect::<Vec<_>>();
    for route in [
        ("__start__", "classify"),
        ("classify", "analyst"),
        ("classify", "decline"),
        ("analyst", "fact_checker"),
        ("fact_checker", "reporter"),
    ] {
        assert!(routes.contains(&route), "missing route {route:?} in {routes:?}");
    }
    assert_eq!(routes.len(), 5, "{routes:?}");
}

#[test]
fn mcp_tools_resolve_to_the_server_function() {
    let sg = static_graph();
    let tool = sg.node("tool:find_passage").unwrap();
    assert_eq!(tool.framework.as_deref(), Some("mcp"));
    assert_eq!(tool.code_unit.as_deref(), Some("fn:reference_agent/docs_server.py:find_passage"));
    assert!(sg
        .edges
        .iter()
        .any(|e| e.kind == EdgeKind::UsesTool && e.from == "agent:analyst" && e.to == "tool:find_passage"));
}

#[test]
fn the_remote_agent_calls_the_app_served_over_a2a() {
    let sg = static_graph();
    assert!(sg
        .edges
        .iter()
        .any(|e| e.kind == EdgeKind::Calls && e.from == "agent:fact_checker" && e.to == "graph:checker"));
}

#[test]
fn every_step_matches_its_labelled_static_node_in_both_span_sources() {
    let runs = runs();
    let fg = build_forward_graph(&static_graph(), &runs, MatchConfig::ALL);
    let m = evaluate(&runs, &fg.matches, &labels());
    assert_eq!(m.unlabelled, 0);
    assert_eq!(m.labelled, 32);
    assert!(m.errors.is_empty(), "{:?}", m.errors);
    assert_eq!((m.precision, m.recall), (1.0, 1.0));
    assert_eq!(fg.methods.get("registered_name"), Some(&31));
    assert_eq!(fg.methods.get("signature"), Some(&1));
}

#[test]
fn routes_remote_calls_and_mcp_tool_calls_are_counted_over_runs() {
    let fg = build_forward_graph(&static_graph(), &runs(), MatchConfig::ALL);
    let route = |from: &str, to: &str| {
        let e = edge(&fg, EdgeKind::MayRouteTo, &format!("{NODE}{from}"), &format!("{NODE}{to}"));
        (e.count, e.coverage)
    };
    assert_eq!(route("__start__", "classify"), (3, Coverage::Hit));
    assert_eq!(route("classify", "analyst"), (2, Coverage::Hit));
    assert_eq!(route("classify", "decline"), (1, Coverage::Hit));
    assert_eq!(route("analyst", "fact_checker"), (2, Coverage::Hit));
    assert_eq!(route("fact_checker", "reporter"), (2, Coverage::Hit));
    // The checker's spans join the caller's trace through the adapter's
    // traceparent hook, under the remote agent's span.
    let e = edge(&fg, EdgeKind::Calls, "agent:fact_checker", "graph:checker");
    assert_eq!((e.count, e.coverage), (2, Coverage::Hit));
    assert_eq!(edge(&fg, EdgeKind::Calls, "graph:checker", "agent:checker").count, 2);
    let e = edge(&fg, EdgeKind::UsesTool, "model:scripted-analyst", "tool:find_passage");
    assert_eq!((e.count, e.runs), (2, 2));
    assert_eq!(edge(&fg, EdgeKind::UsesTool, "model:scripted-analyst", "tool:arithmetic").count, 2);
    assert!(fg.edges.iter().all(|e| e.coverage != Coverage::RuntimeOnly));
    assert!(fg.nodes.iter().all(|n| n.coverage != Coverage::RuntimeOnly));
}

#[test]
fn the_declined_branch_is_unhit_until_a_run_takes_it() {
    let runs = runs();
    let answered = build_forward_graph(&static_graph(), &runs[..2], MatchConfig::ALL);
    assert_eq!(coverage(&answered, &format!("{NODE}decline")), Coverage::Unhit);
    assert_eq!(
        edge(&answered, EdgeKind::MayRouteTo, &format!("{NODE}classify"), &format!("{NODE}decline")).coverage,
        Coverage::Unhit
    );
    let declined = build_forward_graph(&static_graph(), &runs[2..], MatchConfig::ALL);
    assert_eq!(coverage(&declined, &format!("{NODE}decline")), Coverage::Hit);
    for unhit in ["analyst", "fact_checker", "reporter"] {
        assert_eq!(coverage(&declined, &format!("{NODE}{unhit}")), Coverage::Unhit, "{unhit}");
    }
    assert_eq!(coverage(&declined, "graph:checker"), Coverage::Unhit);
    assert_eq!(coverage(&declined, "tool:find_passage"), Coverage::Unhit);
}
