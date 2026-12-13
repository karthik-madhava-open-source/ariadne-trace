//! Per-step scores from pluggable evaluators, rolled up to agent and run.
//!
//! Every evaluator takes a [`Step`] with its causal context and returns a value
//! in [0, 1] (1 = good) with a rationale, or `None` when it does not apply.
//! The rule evaluators here are free and run first; LLM-judge evaluators live
//! in `ariadne-trace-blame` and plug into the same trait. Cost and latency are
//! reported as raw measurements (`cost_usd`, `latency_ms`), not as [0, 1]
//! scores, and roll up as sums.

use std::collections::BTreeMap;

use ariadne_trace_model::{Edge, MatchMethod, RunGraph, Score, ScoreTarget, Step, StepKind};

use crate::dataflow::RunIndex;
use crate::path::CausalPath;
use crate::text::{numbers, Payload};

pub struct EvalContext<'a> {
    pub ix: &'a RunIndex<'a>,
    pub feeds: &'a [Edge],
    pub path: Option<&'a CausalPath>,
}

impl EvalContext<'_> {
    pub fn run(&self) -> &RunGraph {
        self.ix.run
    }

    /// Steps that fed `step_id`.
    pub fn sources(&self, step_id: &str) -> Vec<&Step> {
        self.feeds
            .iter()
            .filter(|e| e.to == step_id && e.method != Some(MatchMethod::Containment))
            .filter_map(|e| self.run().step(&e.from))
            .collect()
    }
}

pub trait StepEvaluator {
    fn name(&self) -> &str;
    /// `true` for measurements (summed in roll-ups) rather than [0, 1] scores.
    fn is_measurement(&self) -> bool {
        false
    }
    fn evaluate(&self, ctx: &EvalContext, step: &Step) -> Option<(f64, Option<String>)>;
}

/// Tool executed without an error status or an error-shaped result.
pub struct ToolSuccess;

impl StepEvaluator for ToolSuccess {
    fn name(&self) -> &str {
        "tool_success"
    }
    fn evaluate(&self, _: &EvalContext, s: &Step) -> Option<(f64, Option<String>)> {
        if s.kind != StepKind::Tool {
            return None;
        }
        if s.error {
            return Some((0.0, Some("span status is error".into())));
        }
        let out = s.output.as_deref().unwrap_or("");
        let status_error = serde_json::from_str::<serde_json::Value>(out)
            .ok()
            .and_then(|v| v.get("status").and_then(|x| x.as_str()).map(|x| x.eq_ignore_ascii_case("error")))
            .unwrap_or(false);
        let content = Payload::parse(Some(out), 1).text;
        let lead = content.trim_start();
        if status_error
            || lead.starts_with("error")
            || lead.starts_with("traceback")
            || lead.starts_with("exception")
        {
            return Some((0.0, Some(format!("tool returned an error: {}", clip(lead, 120)))));
        }
        Some((1.0, None))
    }
}

/// The arguments a tool ran with match what the model asked for (by tool-call id).
pub struct ToolArgsMatchRequest;

impl StepEvaluator for ToolArgsMatchRequest {
    fn name(&self) -> &str {
        "tool_args_match_request"
    }
    fn evaluate(&self, ctx: &EvalContext, s: &Step) -> Option<(f64, Option<String>)> {
        let call = s.tool_call_id.as_deref()?;
        let requester =
            ctx.sources(&s.id).into_iter().find(|r| r.output.as_deref().is_some_and(|o| o.contains(call)))?;
        let args = requested_args(requester.output.as_deref()?, call)?;
        let input = Payload::parse(s.input.as_deref(), 1);
        let want = Payload::parse(Some(&args.to_string()), 1);
        if want.units.is_empty() {
            return None;
        }
        let missing: Vec<&String> = want.units.iter().filter(|u| !input.contains(u)).collect();
        let v = 1.0 - missing.len() as f64 / want.units.len() as f64;
        let why = (!missing.is_empty()).then(|| format!("requested args not passed to tool: {missing:?}"));
        Some((v, why))
    }
}

/// Finds the `args` / `arguments` object of the tool call with id `call` in a
/// model output, whatever the envelope.
fn requested_args(output: &str, call: &str) -> Option<serde_json::Value> {
    fn find(v: &serde_json::Value, call: &str) -> Option<serde_json::Value> {
        match v {
            serde_json::Value::Object(o) => {
                if o.get("id").and_then(|x| x.as_str()) == Some(call) {
                    let a = o
                        .get("args")
                        .or_else(|| o.get("arguments"))
                        .or_else(|| o.get("input"))
                        .or_else(|| o.get("function").and_then(|f| f.get("arguments")));
                    if let Some(a) = a {
                        return Some(a.clone());
                    }
                }
                o.values().find_map(|x| find(x, call))
            }
            serde_json::Value::Array(a) => a.iter().find_map(|x| find(x, call)),
            _ => None,
        }
    }
    find(&serde_json::from_str(output).ok()?, call)
}

/// Numbers a model states that appear nowhere in what it read: a cheap,
/// rule-based check of faithfulness to inputs.
pub struct NumericGrounding;

impl StepEvaluator for NumericGrounding {
    fn name(&self) -> &str {
        "numeric_grounding"
    }
    fn evaluate(&self, _: &EvalContext, s: &Step) -> Option<(f64, Option<String>)> {
        if s.kind != StepKind::Llm {
            return None;
        }
        let out = Payload::parse(s.output.as_deref(), 1).text;
        let inp = Payload::parse(s.input.as_deref(), 1).text;
        let said = numbers(&out);
        if said.is_empty() {
            return None;
        }
        let mut seen: std::collections::HashSet<String> = numbers(&inp).into_iter().collect();
        // "17%" in the input supports 0.17 in the output.
        for pct in percents(&inp) {
            seen.insert(fmt_num(pct / 100.0));
        }
        let unsupported: Vec<&String> = said.iter().filter(|n| !seen.contains(*n)).collect();
        let v = 1.0 - unsupported.len() as f64 / said.len() as f64;
        let why = (!unsupported.is_empty())
            .then(|| format!("numbers not found in the step's input: {unsupported:?}"));
        Some((v, why))
    }
}

fn percents(text: &str) -> Vec<f64> {
    let mut out = Vec::new();
    for (i, _) in text.match_indices('%') {
        let head = &text[..i];
        let start = head
            .char_indices()
            .rev()
            .find(|(_, c)| !(c.is_ascii_digit() || *c == '.'))
            .map_or(0, |(j, c)| j + c.len_utf8());
        if let Ok(v) = head[start..].parse::<f64>() {
            out.push(v);
        }
    }
    out
}

fn fmt_num(v: f64) -> String {
    numbers(&format!("{}", (v * 1e9).round() / 1e9)).pop().unwrap_or_default()
}

pub struct Latency;

impl StepEvaluator for Latency {
    fn name(&self) -> &str {
        "latency_ms"
    }
    fn is_measurement(&self) -> bool {
        true
    }
    fn evaluate(&self, _: &EvalContext, s: &Step) -> Option<(f64, Option<String>)> {
        (s.end_unix_nano > 0).then(|| (s.latency_nanos() as f64 / 1e6, None))
    }
}

pub struct Cost;

impl StepEvaluator for Cost {
    fn name(&self) -> &str {
        "cost_usd"
    }
    fn is_measurement(&self) -> bool {
        true
    }
    fn evaluate(&self, _: &EvalContext, s: &Step) -> Option<(f64, Option<String>)> {
        s.cost_usd.map(|c| (c, None))
    }
}

/// The free rule evaluators.
pub fn default_evaluators() -> Vec<Box<dyn StepEvaluator>> {
    vec![
        Box::new(ToolSuccess),
        Box::new(ToolArgsMatchRequest),
        Box::new(NumericGrounding),
        Box::new(Latency),
        Box::new(Cost),
    ]
}

/// Scores the causal path's steps (or every non-container step with no path).
pub fn score_steps(ctx: &EvalContext, evaluators: &[Box<dyn StepEvaluator>]) -> Vec<Score> {
    let ids: Vec<&str> = match ctx.path {
        Some(p) => p.steps.iter().map(String::as_str).collect(),
        None => ctx.run().steps.iter().map(|s| s.id.as_str()).filter(|id| !ctx.ix.is_container(id)).collect(),
    };
    let mut out = Vec::new();
    for id in ids {
        let Some(step) = ctx.run().step(id) else { continue };
        for ev in evaluators {
            if let Some((value, rationale)) = ev.evaluate(ctx, step) {
                out.push(Score {
                    id: format!("{}:{}", ev.name(), id),
                    target: ScoreTarget::Step(id.to_string()),
                    evaluator: ev.name().to_string(),
                    value,
                    rationale,
                });
            }
        }
    }
    out
}

/// Agent- and run-level scores: the mean of each evaluator's step scores
/// (sum for measurements; pass `measurements` = the evaluator names that are).
pub fn rollup(run: &RunGraph, step_scores: &[Score], measurements: &[&str]) -> Vec<Score> {
    let mut by_agent: BTreeMap<(String, String), Vec<f64>> = BTreeMap::new();
    let mut by_run: BTreeMap<String, Vec<f64>> = BTreeMap::new();
    for s in step_scores {
        let ScoreTarget::Step(id) = &s.target else { continue };
        let agent = run.step(id).and_then(|st| st.agent.clone());
        if let Some(a) = agent {
            by_agent.entry((a, s.evaluator.clone())).or_default().push(s.value);
        }
        by_run.entry(s.evaluator.clone()).or_default().push(s.value);
    }
    let agg = |ev: &str, v: &[f64]| {
        let sum: f64 = v.iter().sum();
        if measurements.contains(&ev) {
            sum
        } else {
            sum / v.len() as f64
        }
    };
    let mut out = Vec::new();
    for ((agent, ev), v) in by_agent {
        let id = format!("{}/{}", run.run.id, agent);
        out.push(Score {
            id: format!("{ev}:{id}"),
            target: ScoreTarget::Agent(id),
            evaluator: ev.clone(),
            value: agg(&ev, &v),
            rationale: Some(format!("over {} step(s)", v.len())),
        });
    }
    for (ev, v) in by_run {
        out.push(Score {
            id: format!("{ev}:{}", run.run.id),
            target: ScoreTarget::Run(run.run.id.clone()),
            evaluator: ev.clone(),
            value: agg(&ev, &v),
            rationale: Some(format!("over {} step(s)", v.len())),
        });
    }
    out
}

pub(crate) fn clip(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        format!("{}…", s.chars().take(n).collect::<String>())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dataflow::tests::{graph, step};
    use crate::{infer_feeds, DataflowConfig};

    #[test]
    fn percents_handle_multibyte_text() {
        assert_eq!(percents("a†12% and ¼5.5%"), vec![12.0, 5.5]);
        assert_eq!(percents("†%"), Vec::<f64>::new());
    }

    #[test]
    fn rules_flag_tool_errors_and_invented_numbers() {
        let mut t = step("t", StepKind::Tool, "calc", "2 +", "Error: unexpected end of input", 1);
        t.agent = Some("solver".into());
        let mut l = step("l", StepKind::Llm, "llm", "revenue was 4,200,000", "17% of it is 900000", 2);
        l.agent = Some("solver".into());
        let g = graph(vec![t, l], &[]);
        let feeds = infer_feeds(&g, &DataflowConfig::default());
        let ix = RunIndex::new(&g, 6);
        let ctx = EvalContext { ix: &ix, feeds: &feeds, path: None };
        let scores = score_steps(&ctx, &default_evaluators());
        let get = |ev: &str, id: &str| {
            scores
                .iter()
                .find(|s| s.evaluator == ev && s.target == ScoreTarget::Step(id.into()))
                .map(|s| s.value)
        };
        assert_eq!(get("tool_success", "t"), Some(0.0));
        // 17 and 900000 are not in the input; 4,200,000 is not repeated.
        assert_eq!(get("numeric_grounding", "l"), Some(0.0));
        let up = rollup(&g, &scores, &["latency_ms", "cost_usd"]);
        assert!(up
            .iter()
            .any(|s| s.target == ScoreTarget::Agent("r/solver".into()) && s.evaluator == "tool_success"));
        let lat = up
            .iter()
            .find(|s| s.target == ScoreTarget::Run("r".into()) && s.evaluator == "latency_ms")
            .unwrap();
        assert!(lat.value > 0.0);
    }
}
