//! Loaders for the TraceElephant and Who&When failure-attribution benchmarks.
//!
//! TraceElephant (<https://github.com/TraceElephant/TraceElephant>, data on
//! Hugging Face at `TraceElephant/TraceElephant`, CC BY 4.0) stores each
//! failed run as a directory under `<system>-runs-*/<task>/`:
//!
//! - `trace_metadata.json`: `task_instruction`, `ground_truth` or
//!   `tests_status`, `mistake_agent`, `mistake_step`, `system_name`,
//!   `agent_system_intro`;
//! - `step_records.json`: one record per agent step, with `agent_name`,
//!   `input` (the model request, full message history) and `output` (the model
//!   response, often a Python `ChatCompletion(...)` repr). The paper's field
//!   names (`input_context`, `output_content`, `tool_logs`) are read too.
//!
//! An older layout (`summary.json` + `history.json` with `request` and
//! `response`) and the flat Who&When layout (one `<task>.json` with
//! `history: [{name, role, content}]`, `question`, `mistake_agent`,
//! `mistake_step`) are also read.
//!
//! Each record becomes one model step (`s0001`, `s0002`, ...); a record's
//! `tool_logs` become a tool step right after it. Whether `mistake_step`
//! counts from 0 or 1 differs between datasets, so [`detect_step_base`]
//! picks the base under which labelled agents match the records' agents.

use std::path::{Path, PathBuf};

use ariadne_trace_model::{Edge, EdgeKind, Outcome, Run, RunGraph, SourceSchema, Step, StepKind};
use serde_json::Value;

use crate::judge::TaskContext;

/// One labelled failure.
#[derive(Debug, Clone)]
pub struct Case {
    pub task_id: String,
    pub system: Option<String>,
    pub task: TaskContext,
    pub mistake_agent: String,
    /// As stored in the dataset; see [`detect_step_base`].
    pub mistake_step: i64,
    pub run: RunGraph,
    /// Step id of each record, in record order.
    pub records: Vec<String>,
    /// Whether records carry model inputs (TraceElephant) or only outputs (Who&When).
    pub has_inputs: bool,
}

impl Case {
    /// Record index (0-based) of a step id, tool steps mapping to their record.
    pub fn record_of(&self, step_id: &str) -> Option<usize> {
        let base = step_id.split('.').next()?;
        self.records.iter().position(|r| r == base)
    }
}

fn read_json(p: &Path) -> Result<Value, String> {
    let b = std::fs::read(p).map_err(|e| format!("{}: {e}", p.display()))?;
    serde_json::from_slice(&b).map_err(|e| format!("{}: {e}", p.display()))
}

fn s(v: &Value) -> Option<String> {
    match v {
        Value::Null => None,
        Value::String(x) => Some(x.clone()),
        other => Some(other.to_string()),
    }
}

fn int(v: &Value) -> Option<i64> {
    v.as_i64().or_else(|| v.as_str().and_then(|x| x.trim().parse().ok()))
}

/// Loads every case under `root`, sorted by system then task id.
pub fn load_dir(root: &Path) -> Result<Vec<Case>, String> {
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(root)
        .map_err(|e| format!("{}: {e}", root.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .collect();
    dirs.sort();
    let structured: Vec<&PathBuf> = dirs
        .iter()
        .filter(|d| d.is_dir() && d.file_name().is_some_and(|n| n.to_string_lossy().contains("-runs-")))
        .collect();
    let mut out = Vec::new();
    if !structured.is_empty() {
        for runs_dir in structured {
            let prefix = runs_dir
                .file_name()
                .unwrap()
                .to_string_lossy()
                .split("-runs-")
                .next()
                .unwrap_or("")
                .to_string();
            let mut tasks: Vec<PathBuf> = std::fs::read_dir(runs_dir)
                .map_err(|e| e.to_string())?
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| p.is_dir())
                .collect();
            tasks.sort();
            for t in tasks {
                if let Some(c) = load_task_dir(&t, &prefix)? {
                    out.push(c);
                }
            }
        }
    } else {
        for f in dirs.iter().filter(|p| p.extension().is_some_and(|e| e == "json")) {
            if let Some(c) = load_who_when(f)? {
                out.push(c);
            }
        }
    }
    Ok(out)
}

fn load_task_dir(dir: &Path, prefix: &str) -> Result<Option<Case>, String> {
    let task_id = dir.file_name().unwrap().to_string_lossy().to_string();
    let (meta, records, old) =
        if dir.join("trace_metadata.json").exists() && dir.join("step_records.json").exists() {
            (read_json(&dir.join("trace_metadata.json"))?, read_json(&dir.join("step_records.json"))?, false)
        } else if dir.join("summary.json").exists() && dir.join("history.json").exists() {
            (read_json(&dir.join("summary.json"))?, read_json(&dir.join("history.json"))?, true)
        } else {
            return Ok(None);
        };
    let (Some(agent), Some(step)) = (s(&meta["mistake_agent"]), int(&meta["mistake_step"])) else {
        return Ok(None);
    };
    let records = records.as_array().cloned().unwrap_or_default();
    let task = TaskContext {
        task: s(&meta["task_instruction"]).or_else(|| s(&meta["question"])).unwrap_or_default(),
        expected: meta.get("tests_status").filter(|v| !v.is_null()).map(|v| format!("tests: {v}")).or_else(
            || s(&meta["ground_truth"]).filter(|g| !g.is_empty()).map(|g| format!("correct answer: {g}")),
        ),
        system: s(&meta["agent_system_intro"]).filter(|x| !x.is_empty()),
    };
    let system = s(&meta["system_name"]).or_else(|| (!prefix.is_empty()).then(|| prefix.to_string()));
    let steps: Vec<RecordStep> = records
        .iter()
        .map(|r| {
            let (input, output) = if old {
                (r.get("request").cloned(), r.get("response").map(response_text))
            } else {
                (
                    r.get("input").or_else(|| r.get("input_context")).cloned(),
                    r.get("output").or_else(|| r.get("output_content")).map(response_text),
                )
            };
            RecordStep {
                agent: s(&r["agent_name"]).unwrap_or_else(|| "Unknown".into()),
                input: input.filter(|v| !v.is_null()).map(|v| s(&v).unwrap_or_default()),
                output: output.unwrap_or_default(),
                // A tool execution record (an object with the tool's outputs)
                // becomes its own step. A list of tool *calls* is already in
                // the model's output, and its results arrive in the next
                // record's input, so it adds no step.
                tool: r.get("tool_logs").filter(|t| t.is_object()).cloned(),
            }
        })
        .collect();
    let has_inputs = steps.iter().any(|r| r.input.is_some());
    let (run, ids) = build_run(&task_id, &task.task, steps);
    Ok(Some(Case {
        task_id,
        system,
        task,
        mistake_agent: agent,
        mistake_step: step,
        run,
        records: ids,
        has_inputs,
    }))
}

fn load_who_when(f: &Path) -> Result<Option<Case>, String> {
    let v = read_json(f)?;
    let (Some(agent), Some(step)) = (s(&v["mistake_agent"]), int(&v["mistake_step"])) else {
        return Ok(None);
    };
    let task_id = f.file_stem().unwrap().to_string_lossy().to_string();
    let task = TaskContext {
        task: s(&v["question"]).unwrap_or_default(),
        expected: s(&v["ground_truth"]).filter(|g| !g.is_empty()).map(|g| format!("correct answer: {g}")),
        system: None,
    };
    let steps = v["history"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|h| RecordStep {
            agent: who_when_agent(h),
            input: None,
            output: s(&h["content"]).unwrap_or_default(),
            tool: None,
        })
        .collect();
    let (run, ids) = build_run(&task_id, &task.task, steps);
    Ok(Some(Case {
        task_id,
        system: Some("who_and_when".into()),
        task,
        mistake_agent: agent,
        mistake_step: step,
        run,
        records: ids,
        has_inputs: false,
    }))
}

/// Who&When agent name. Hand-Crafted items only carry a role such as
/// `Orchestrator (thought)` or `Orchestrator (-> WebSurfer)`, while the labels
/// use the bare name, so the parenthesised suffix is dropped.
fn who_when_agent(h: &Value) -> String {
    let raw = s(&h["name"]).or_else(|| s(&h["role"])).unwrap_or_else(|| "Unknown".into());
    match raw.split_once(" (") {
        Some((head, _)) if !head.trim().is_empty() => head.trim().to_string(),
        _ => raw,
    }
}

struct RecordStep {
    agent: String,
    input: Option<String>,
    output: String,
    tool: Option<Value>,
}

/// Text of a model response: a `ChatCompletion(...)` repr is reduced to the
/// message content and tool calls; JSON responses keep their structure.
pub fn response_text(v: &Value) -> String {
    let raw = match v {
        Value::String(x) => x.clone(),
        Value::Object(o) if o.contains_key("raw_output") => s(&o["raw_output"]).unwrap_or_default(),
        other => return other.to_string(),
    };
    if !raw.starts_with("ChatCompletion(") {
        return raw;
    }
    let mut parts = Vec::new();
    if let Some(c) = repr_field(&raw, "content") {
        parts.push(c);
    }
    let mut rest = raw.as_str();
    while let Some(i) = rest.find("Function(arguments=") {
        rest = &rest[i..];
        let args = repr_field(rest, "arguments").unwrap_or_default();
        let name = repr_field(rest, "name").unwrap_or_default();
        parts.push(format!("call {name}({args})"));
        rest = &rest["Function(".len()..];
    }
    parts.join("\n")
}

/// Value of `field='...'` (or `field="..."`) in a Python repr, unescaped.
fn repr_field(raw: &str, field: &str) -> Option<String> {
    let mut search = raw;
    loop {
        let i = search.find(&format!("{field}="))?;
        let after = &search[i + field.len() + 1..];
        let preceded_ok =
            i == 0 || !search.as_bytes()[i - 1].is_ascii_alphanumeric() && search.as_bytes()[i - 1] != b'_';
        let q = after.chars().next()?;
        if !preceded_ok || (q != '\'' && q != '"') {
            search = after;
            continue;
        }
        let mut out = String::new();
        let mut chars = after[1..].chars();
        while let Some(c) = chars.next() {
            match c {
                '\\' => match chars.next()? {
                    'n' => out.push('\n'),
                    't' => out.push('\t'),
                    other => out.push(other),
                },
                c if c == q => return Some(out),
                c => out.push(c),
            }
        }
        return Some(out);
    }
}

fn build_run(task_id: &str, task: &str, recs: Vec<RecordStep>) -> (RunGraph, Vec<String>) {
    let mut steps = Vec::new();
    let mut ids = Vec::new();
    for (i, r) in recs.into_iter().enumerate() {
        let id = format!("s{:04}", i + 1);
        let t = (i as u64 + 1) * 100;
        ids.push(id.clone());
        steps.push(Step {
            id: id.clone(),
            run_id: task_id.into(),
            kind: StepKind::Llm,
            name: r.agent.clone(),
            schema: SourceSchema::OpenInference,
            agent: Some(r.agent.clone()),
            model: None,
            tool_name: None,
            tool_call_id: None,
            input: r.input,
            output: Some(r.output),
            tokens: Default::default(),
            cost_usd: None,
            start_unix_nano: t,
            end_unix_nano: t + 50,
            error: false,
            code: None,
            attributes: Default::default(),
        });
        if let Some(tool) = r.tool {
            let status = s(&tool["execution_status"]).unwrap_or_default().to_lowercase();
            steps.push(Step {
                id: format!("{id}.tool"),
                run_id: task_id.into(),
                kind: StepKind::Tool,
                name: s(&tool["tool_name"]).unwrap_or_else(|| "tool".into()),
                schema: SourceSchema::OpenInference,
                agent: Some(r.agent),
                model: None,
                tool_name: s(&tool["tool_name"]),
                tool_call_id: None,
                input: s(&tool["input_arguments"]),
                output: s(&tool["outputs"]),
                tokens: Default::default(),
                cost_usd: None,
                start_unix_nano: t + 60,
                end_unix_nano: t + 90,
                error: !status.is_empty() && !matches!(status.as_str(), "success" | "succeeded" | "ok" | "0"),
                code: None,
                attributes: Default::default(),
            });
        }
    }
    let edges =
        steps.windows(2).map(|w| Edge::new(EdgeKind::Follows, w[0].id.clone(), w[1].id.clone())).collect();
    let run = RunGraph {
        run: Run {
            id: task_id.into(),
            service: None,
            agent_version: None,
            task_id: Some(task_id.into()),
            input: Some(task.into()),
            final_output: steps.last().and_then(|s: &Step| s.output.clone()),
            outcome: Outcome::Fail,
            start_unix_nano: 0,
            end_unix_nano: steps.last().map_or(0, |s| s.end_unix_nano),
        },
        steps,
        agents: vec![],
        tools: vec![],
        edges,
    };
    (run, ids)
}

/// Counts, for step bases 0 and 1, how many labels name the agent of the
/// record they point at; returns the better base and both counts.
pub fn detect_step_base(cases: &[Case]) -> (i64, [usize; 2]) {
    let agree = |base: i64| {
        cases
            .iter()
            .filter(|c| {
                let i = c.mistake_step - base;
                i >= 0
                    && (i as usize) < c.records.len()
                    && c.run
                        .step(&c.records[i as usize])
                        .and_then(|s| s.agent.as_deref())
                        .is_some_and(|a| a.eq_ignore_ascii_case(c.mistake_agent.trim()))
            })
            .count()
    };
    let counts = [agree(0), agree(1)];
    (if counts[1] >= counts[0] { 1 } else { 0 }, counts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chat_completion_repr_is_reduced_to_content_and_calls() {
        let raw = Value::String("ChatCompletion(id='x', choices=[Choice(finish_reason='stop', index=0, message=ChatCompletionMessage(content='It\\'s 42.\\nDone', role='assistant', tool_calls=[ChatCompletionMessageToolCall(id='c1', function=Function(arguments='{\"q\": \"x\"}', name='search'), type='function')]))])".into());
        assert_eq!(response_text(&raw), "It's 42.\nDone\ncall search({\"q\": \"x\"})");
    }

    #[test]
    fn plain_and_json_responses_pass_through() {
        assert_eq!(response_text(&Value::String("hello".into())), "hello");
        assert_eq!(response_text(&serde_json::json!({"a": 1})), "{\"a\":1}");
    }
}
