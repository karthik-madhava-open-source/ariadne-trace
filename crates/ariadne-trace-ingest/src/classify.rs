//! Decides whether a span is an agent step, and of what kind.

use ariadne_trace_model::{SourceSchema, StepKind};

use crate::attrs::{metadata_field, str_of};
use crate::decode::SpanRecord;
use crate::keys::*;

/// The schema and step kind of a span that is an agent step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Classification {
    pub schema: SourceSchema,
    pub kind: StepKind,
}

/// Classifies one span. Returns `None` for spans that are not agent steps:
/// spans from neither schema, and OpenInference plumbing (internal CHAIN,
/// PROMPT, EVALUATOR spans), which the step tree skips over.
///
/// `is_root` is true when the span has no parent in its trace.
///
/// When a span carries both schemas, OTel GenAI wins: it is the primary ingest
/// schema in the spec.
pub fn classify(span: &SpanRecord, is_root: bool) -> Option<Classification> {
    if let Some(op) = str_of(&span.attributes, &[GENAI_OPERATION]) {
        return Some(Classification { schema: SourceSchema::OtelGenAi, kind: genai_kind(&op) });
    }
    if let Some(kind) = str_of(&span.attributes, &[OI_SPAN_KIND]) {
        return openinference_kind(&kind.to_ascii_uppercase(), span, is_root)
            .map(|kind| Classification { schema: SourceSchema::OpenInference, kind });
    }
    None
}

fn genai_kind(op: &str) -> StepKind {
    match op {
        "chat" | "text_completion" | "generate_content" => StepKind::Llm,
        "embeddings" | "retrieval" => StepKind::Retrieval,
        "execute_tool" => StepKind::Tool,
        "invoke_agent" => StepKind::Agent,
        "plan" => StepKind::Plan,
        // One node of a workflow graph, such as a function node of a Google
        // ADK 2 `Workflow`. Agent nodes come as `invoke_agent`.
        "invoke_node" => StepKind::Node,
        // invoke_workflow, and invoke_{framework_entrypoint} such as invoke_runner.
        op if op.starts_with("invoke_") => StepKind::Workflow,
        // create_agent and anything newer than this mapping.
        _ => StepKind::Other,
    }
}

fn openinference_kind(kind: &str, span: &SpanRecord, is_root: bool) -> Option<StepKind> {
    Some(match kind {
        "LLM" => StepKind::Llm,
        "TOOL" => StepKind::Tool,
        "AGENT" => StepKind::Agent,
        "RETRIEVER" | "RERANKER" | "EMBEDDING" => StepKind::Retrieval,
        "GUARDRAIL" => StepKind::Guardrail,
        "DECISION" => StepKind::Plan,
        "CHAIN" => {
            if is_graph_node(span) {
                StepKind::Node
            } else if is_root || is_adk_invocation(span) {
                StepKind::Workflow
            } else if has_code_location(span) {
                // A user function the adapter stamped, e.g. a router.
                StepKind::Function
            } else {
                // Framework plumbing (RunnableSequence, ChannelWrite, routers
                // inside a node). Not a step.
                return None;
            }
        }
        // PROMPT renders a template; EVALUATOR is someone else's eval. Neither
        // is agent behaviour.
        _ => return None,
    })
}

/// The OpenInference Google ADK instrumentor's runner span, `invocation
/// [app]`. It is a run of an agent tree even when it is not the trace root:
/// an agent served over A2A runs one inside its caller's trace.
fn is_adk_invocation(span: &SpanRecord) -> bool {
    span.name.starts_with("invocation [")
        && span.scope.as_deref().is_some_and(|s| s.starts_with("openinference.instrumentation.google_adk"))
}

fn has_code_location(span: &SpanRecord) -> bool {
    span.attributes.contains_key(CODE_FILE) || span.attributes.contains_key(CODE_FILE_OLD)
}

/// A CHAIN span is a graph node when it says so with `graph.node.id`, or, for
/// LangGraph, when its metadata names the node and the span is that node's
/// own span (not a runnable nested inside it, which inherits the metadata).
pub(crate) fn is_graph_node(span: &SpanRecord) -> bool {
    if span.attributes.contains_key(OI_GRAPH_NODE_ID) {
        return true;
    }
    match metadata_field(&span.attributes, "langgraph_node") {
        Some(serde_json::Value::String(node)) => node == span.name,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use serde_json::json;

    use super::*;

    fn span(name: &str, attrs: serde_json::Value) -> SpanRecord {
        SpanRecord {
            trace_id: "t".into(),
            span_id: "s".into(),
            parent_span_id: None,
            name: name.into(),
            scope: None,
            start_unix_nano: 0,
            end_unix_nano: 0,
            status_error: false,
            status_message: None,
            attributes: serde_json::from_value::<BTreeMap<_, _>>(attrs).unwrap(),
            resource: BTreeMap::new(),
        }
    }

    #[test]
    fn genai_operations_map_to_step_kinds() {
        let cases = [
            ("chat", StepKind::Llm),
            ("execute_tool", StepKind::Tool),
            ("invoke_agent", StepKind::Agent),
            ("invoke_workflow", StepKind::Workflow),
            ("invoke_runner", StepKind::Workflow),
            ("plan", StepKind::Plan),
            ("invoke_node", StepKind::Node),
            ("embeddings", StepKind::Retrieval),
            ("create_agent", StepKind::Other),
        ];
        for (op, want) in cases {
            let c = classify(&span("x", json!({ "gen_ai.operation.name": op })), false).unwrap();
            assert_eq!(c.kind, want, "{op}");
            assert_eq!(c.schema, SourceSchema::OtelGenAi);
        }
    }

    #[test]
    fn langgraph_node_chain_is_a_node_but_nested_chain_is_not() {
        let md = json!({ "langgraph_node": "planner", "langgraph_step": 1 }).to_string();
        let node = span("planner", json!({ "openinference.span.kind": "CHAIN", "metadata": md }));
        assert_eq!(classify(&node, false).unwrap().kind, StepKind::Node);
        let nested = span("RunnableSequence", json!({ "openinference.span.kind": "CHAIN", "metadata": md }));
        assert_eq!(classify(&nested, false), None);
        let router = span(
            "route",
            json!({ "openinference.span.kind": "CHAIN", "metadata": md, "code.file.path": "agent.py" }),
        );
        assert_eq!(classify(&router, false).unwrap().kind, StepKind::Function);
    }

    #[test]
    fn root_chain_is_a_workflow() {
        let root = span("LangGraph", json!({ "openinference.span.kind": "CHAIN" }));
        assert_eq!(classify(&root, true).unwrap().kind, StepKind::Workflow);
    }

    #[test]
    fn genai_wins_when_both_schemas_present() {
        let s = span("x", json!({ "gen_ai.operation.name": "chat", "openinference.span.kind": "TOOL" }));
        assert_eq!(classify(&s, false).unwrap().kind, StepKind::Llm);
    }

    #[test]
    fn unrelated_spans_are_not_steps() {
        assert_eq!(classify(&span("GET /", json!({ "http.method": "GET" })), true), None);
    }
}
