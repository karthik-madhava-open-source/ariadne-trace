//! Builds a [`RunGraph`] from all spans of one trace.

use std::collections::{BTreeMap, HashMap};

use ariadne_trace_model::{
    AgentDef, CodeLocation, Edge, EdgeKind, Outcome, Run, RunGraph, SourceSchema, Step, StepKind, Tokens,
    ToolDef,
};

use crate::attrs::{f64_of, str_of, u64_of, Attrs};
use crate::classify::{classify, Classification};
use crate::decode::SpanRecord;
use crate::keys::*;

/// Keys copied into typed [`Step`] fields; everything else stays in
/// `Step::attributes`.
const CONSUMED: &[&str] = &[
    GENAI_OPERATION,
    GENAI_AGENT_NAME,
    GENAI_REQUEST_MODEL,
    GENAI_RESPONSE_MODEL,
    GENAI_TOOL_NAME,
    GENAI_TOOL_CALL_ID,
    GENAI_TOOL_CALL_ARGUMENTS,
    GENAI_TOOL_CALL_RESULT,
    GENAI_INPUT_MESSAGES,
    GENAI_OUTPUT_MESSAGES,
    GENAI_USAGE_INPUT,
    GENAI_USAGE_OUTPUT,
    OI_SPAN_KIND,
    OI_INPUT_VALUE,
    OI_OUTPUT_VALUE,
    OI_MODEL_NAME,
    OI_TOKENS_PROMPT,
    OI_TOKENS_COMPLETION,
    OI_COST_TOTAL,
    OI_TOOL_NAME,
    OI_TOOL_ID,
    OI_TOOL_CALL_ID,
    OI_AGENT_NAME,
    CODE_FILE,
    CODE_FUNCTION,
    CODE_LINE,
    CODE_FILE_OLD,
    CODE_FUNCTION_OLD,
    CODE_LINE_OLD,
];

/// Builds the run graph for `trace_id` from its spans. Spans from other traces
/// are ignored. Duplicate span ids keep the last copy.
///
/// Spans whose parent has not arrived (or was never exported) are treated as
/// roots of the step tree, so a partial trace still yields a usable graph.
pub fn build_run_graph(trace_id: &str, spans: &[SpanRecord]) -> RunGraph {
    let by_id: HashMap<&str, &SpanRecord> =
        spans.iter().filter(|s| s.trace_id == trace_id).map(|s| (s.span_id.as_str(), s)).collect();

    let parent_of = |s: &SpanRecord| -> Option<&SpanRecord> {
        s.parent_span_id.as_deref().and_then(|p| by_id.get(p).copied())
    };

    // Classify every span once.
    let classes: HashMap<&str, Classification> = by_id
        .values()
        .filter_map(|s| classify(s, parent_of(s).is_none()).map(|c| (s.span_id.as_str(), c)))
        .collect();

    // Nearest ancestor that is a step, skipping non-step spans.
    let step_parent = |s: &SpanRecord| -> Option<&str> {
        let mut cur = parent_of(s);
        while let Some(p) = cur {
            if classes.contains_key(p.span_id.as_str()) {
                return Some(p.span_id.as_str());
            }
            cur = parent_of(p);
        }
        None
    };

    // Steps, in start order (span id breaks ties so output is deterministic).
    let mut step_spans: Vec<&SpanRecord> =
        by_id.values().copied().filter(|s| classes.contains_key(s.span_id.as_str())).collect();
    step_spans.sort_by(|a, b| (a.start_unix_nano, &a.span_id).cmp(&(b.start_unix_nano, &b.span_id)));

    let mut parents: HashMap<&str, &str> = HashMap::new();
    for s in &step_spans {
        if let Some(p) = step_parent(s) {
            parents.insert(s.span_id.as_str(), p);
        }
    }

    let mut steps: Vec<Step> = step_spans.iter().map(|s| to_step(s, classes[s.span_id.as_str()])).collect();

    // Agent attribution: nearest Agent step at or above. A workflow with no
    // agent steps (a plain LangGraph graph) leaves it unset rather than
    // inventing an agent from a framework name like "LangGraph".
    let kind_of: HashMap<String, (StepKind, Option<String>)> =
        steps.iter().map(|s| (s.id.clone(), (s.kind, s.agent.clone()))).collect();
    for step in steps.iter_mut() {
        // An explicit agent attribute on the span wins over the tree.
        if step.agent.is_some() {
            continue;
        }
        let mut cur = Some(step.id.as_str());
        let mut found = None;
        while let Some(id) = cur {
            let (k, name) = &kind_of[id];
            if *k == StepKind::Agent {
                found = name.clone();
                break;
            }
            cur = parents.get(id).copied();
        }
        step.agent = found;
    }

    // Edges.
    let mut edges = Vec::new();
    for s in &steps {
        if let Some(p) = parents.get(s.id.as_str()) {
            edges.push(Edge::new(EdgeKind::ParentOf, *p, s.id.clone()));
        }
    }
    for pair in steps.windows(2) {
        edges.push(Edge::new(EdgeKind::Follows, pair[0].id.clone(), pair[1].id.clone()));
    }

    let run = build_run(trace_id, &by_id, &steps, &parents);
    let framework = by_id.values().find_map(|s| str_of(&s.resource, &[ARIADNE_FRAMEWORK]));
    let agents = collect_agents(&steps, framework);
    let tools = collect_tools(&steps, &by_id);

    RunGraph { run, steps, agents, tools, edges }
}

fn to_step(s: &SpanRecord, c: Classification) -> Step {
    let a = &s.attributes;
    let (input, output) = match c.schema {
        SourceSchema::OtelGenAi => (
            str_of(a, &[GENAI_INPUT_MESSAGES, GENAI_TOOL_CALL_ARGUMENTS, OI_INPUT_VALUE]),
            str_of(a, &[GENAI_OUTPUT_MESSAGES, GENAI_TOOL_CALL_RESULT, OI_OUTPUT_VALUE]),
        ),
        SourceSchema::OpenInference => (str_of(a, &[OI_INPUT_VALUE]), str_of(a, &[OI_OUTPUT_VALUE])),
    };
    let tool_name = match c.kind {
        StepKind::Tool => str_of(a, &[GENAI_TOOL_NAME, OI_TOOL_NAME]).or_else(|| Some(s.name.clone())),
        _ => str_of(a, &[GENAI_TOOL_NAME, OI_TOOL_NAME]),
    };
    let agent = match c.kind {
        StepKind::Agent => {
            str_of(a, &[GENAI_AGENT_NAME, OI_AGENT_NAME]).or_else(|| Some(agent_name_from_span(s)))
        }
        _ => str_of(a, &[GENAI_AGENT_NAME, OI_AGENT_NAME]),
    };
    let tool_call_id = str_of(a, &[GENAI_TOOL_CALL_ID, OI_TOOL_CALL_ID, OI_TOOL_ID]).or_else(|| {
        (c.kind == StepKind::Tool).then(|| tool_call_id_from_output(output.as_deref())).flatten()
    });
    let attributes: BTreeMap<_, _> = a
        .iter()
        .filter(|(k, _)| !CONSUMED.contains(&k.as_str()))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();

    Step {
        id: s.span_id.clone(),
        run_id: s.trace_id.clone(),
        kind: c.kind,
        name: s.name.clone(),
        schema: c.schema,
        agent,
        model: str_of(a, &[GENAI_RESPONSE_MODEL, GENAI_REQUEST_MODEL, OI_MODEL_NAME]),
        tool_name,
        tool_call_id,
        input,
        output,
        tokens: Tokens {
            input: u64_of(a, &[GENAI_USAGE_INPUT, OI_TOKENS_PROMPT]),
            output: u64_of(a, &[GENAI_USAGE_OUTPUT, OI_TOKENS_COMPLETION]),
        },
        cost_usd: f64_of(a, &[OI_COST_TOTAL]),
        start_unix_nano: s.start_unix_nano,
        end_unix_nano: s.end_unix_nano,
        error: s.status_error || a.contains_key(ERROR_TYPE),
        code: code_location(a),
        attributes,
    }
}

/// LangChain tool spans carry the call id only inside the serialised
/// ToolMessage they output: `{"type":"tool","data":{"tool_call_id":...}}`.
fn tool_call_id_from_output(output: Option<&str>) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(output?).ok()?;
    let id = v.get("data").and_then(|d| d.get("tool_call_id")).or_else(|| v.get("tool_call_id"))?;
    id.as_str().map(str::to_string)
}

/// GenAI span names are `{operation} {agent name}`; take the agent part.
fn agent_name_from_span(s: &SpanRecord) -> String {
    s.name.strip_prefix("invoke_agent ").unwrap_or(&s.name).to_string()
}

fn code_location(a: &Attrs) -> Option<CodeLocation> {
    let file = str_of(a, &[CODE_FILE, CODE_FILE_OLD])?;
    Some(CodeLocation {
        file,
        function: str_of(a, &[CODE_FUNCTION, CODE_FUNCTION_OLD]),
        line: u64_of(a, &[CODE_LINE, CODE_LINE_OLD]).and_then(|l| u32::try_from(l).ok()),
    })
}

fn build_run(
    trace_id: &str,
    by_id: &HashMap<&str, &SpanRecord>,
    steps: &[Step],
    parents: &HashMap<&str, &str>,
) -> Run {
    let start = by_id.values().map(|s| s.start_unix_nano).min().unwrap_or(0);
    let end = by_id.values().map(|s| s.end_unix_nano).max().unwrap_or(0);
    // The root step: earliest step with no step parent.
    let root = steps.iter().find(|s| !parents.contains_key(s.id.as_str()));
    let root_span = root.and_then(|r| by_id.get(r.id.as_str()).copied());
    let any_span = by_id.values().next().copied();
    let resource = root_span.or(any_span).map(|s| &s.resource);

    let res_str = |keys: &[&str]| resource.and_then(|r| str_of(r, keys));
    let root_str = |keys: &[&str]| root_span.and_then(|s| str_of(&s.attributes, keys));

    let outcome =
        match root_str(&[ARIADNE_RUN_OUTCOME]).or_else(|| res_str(&[ARIADNE_RUN_OUTCOME])).as_deref() {
            Some("pass") => Outcome::Pass,
            Some("fail") => Outcome::Fail,
            _ => Outcome::Unknown,
        };

    Run {
        id: trace_id.to_string(),
        service: res_str(&[SERVICE_NAME]),
        agent_version: res_str(&[ARIADNE_AGENT_VERSION, SERVICE_VERSION]),
        task_id: root_str(&[ARIADNE_TASK_ID]).or_else(|| res_str(&[ARIADNE_TASK_ID])),
        input: root.and_then(|r| r.input.clone()),
        final_output: root.and_then(|r| r.output.clone()),
        outcome,
        start_unix_nano: start,
        end_unix_nano: end,
    }
}

fn collect_agents(steps: &[Step], framework: Option<String>) -> Vec<AgentDef> {
    let mut out: BTreeMap<String, AgentDef> = BTreeMap::new();
    for s in steps.iter().filter(|s| s.kind == StepKind::Agent) {
        let Some(name) = s.agent.clone() else { continue };
        let entry = out.entry(name.clone()).or_insert_with(|| AgentDef {
            id: format!("agent:{name}"),
            name,
            framework: framework.clone(),
            model: None,
            code: None,
        });
        entry.model = entry.model.take().or_else(|| s.model.clone());
        entry.code = entry.code.take().or_else(|| s.code.clone());
    }
    // An agent's model, when it has exactly one, from its LLM steps.
    for agent in out.values_mut() {
        if agent.model.is_some() {
            continue;
        }
        let mut models: Vec<&String> = steps
            .iter()
            .filter(|s| s.kind == StepKind::Llm && s.agent.as_deref() == Some(agent.name.as_str()))
            .filter_map(|s| s.model.as_ref())
            .collect();
        models.sort();
        models.dedup();
        if models.len() == 1 {
            agent.model = Some(models[0].clone());
        }
    }
    out.into_values().collect()
}

fn collect_tools(steps: &[Step], by_id: &HashMap<&str, &SpanRecord>) -> Vec<ToolDef> {
    let mut out: BTreeMap<String, ToolDef> = BTreeMap::new();
    for s in steps.iter().filter(|s| s.kind == StepKind::Tool) {
        let Some(name) = s.tool_name.clone() else { continue };
        let desc = by_id
            .get(s.id.as_str())
            .and_then(|span| str_of(&span.attributes, &[GENAI_TOOL_DESCRIPTION, OI_TOOL_DESCRIPTION]));
        let entry = out.entry(name.clone()).or_insert_with(|| ToolDef {
            id: format!("tool:{name}"),
            name,
            description: None,
            code: None,
        });
        entry.description = entry.description.take().or(desc);
        entry.code = entry.code.take().or_else(|| s.code.clone());
    }
    out.into_values().collect()
}
