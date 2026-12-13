//! Renders a causal path as the steps a judge reads.

use std::collections::HashSet;

use ariadne_trace_model::RunGraph;
use ariadne_trace_reverse::text::Payload;

use crate::judge::JudgeStep;

#[derive(Debug, Clone, Copy)]
pub struct RenderConfig {
    /// Characters kept per field; longer text keeps its head and tail with a
    /// marked cut in the middle. 0 keeps everything.
    pub max_chars: usize,
}

impl Default for RenderConfig {
    fn default() -> Self {
        Self { max_chars: 4000 }
    }
}

/// Keeps head and tail; the cut is marked so the judge knows text is missing.
pub fn clip_middle(s: &str, max: usize) -> String {
    let n = s.chars().count();
    if max == 0 || n <= max {
        return s.to_string();
    }
    let half = max / 2;
    let head: String = s.chars().take(half).collect();
    let tail: String = s.chars().skip(n - half).collect();
    format!("{head} …[{} characters cut]… {tail}", n - 2 * half)
}

/// One [`JudgeStep`] per step id, numbered from 1. Each step shows its output
/// and the part of its input no earlier rendered step had shown, so a long
/// chat history is not repeated at every step.
pub fn render(run: &RunGraph, step_ids: &[String], cfg: RenderConfig) -> Vec<JudgeStep> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut out = Vec::new();
    for (i, id) in step_ids.iter().enumerate() {
        let Some(s) = run.step(id) else { continue };
        let inp = Payload::parse(s.input.as_deref(), 1);
        let mut new: Vec<&str> = Vec::new();
        for (raw, norm) in &inp.leaves {
            if !seen.contains(norm) && !new.contains(&raw.as_str()) {
                new.push(raw);
            }
        }
        let outp = Payload::parse(s.output.as_deref(), 1);
        let output = if outp.leaves.is_empty() {
            s.output.clone().unwrap_or_default()
        } else {
            outp.leaves.iter().map(|(raw, _)| raw.as_str()).collect::<Vec<_>>().join("\n")
        };
        seen.extend(inp.leaves.iter().map(|(_, n)| n.clone()));
        seen.extend(outp.leaves.iter().map(|(_, n)| n.clone()));
        let kind = serde_json::to_value(s.kind)
            .ok()
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_default();
        out.push(JudgeStep {
            step: i + 1,
            agent: s.agent.clone().unwrap_or_else(|| "-".into()),
            kind,
            name: s.tool_name.clone().unwrap_or_else(|| s.name.clone()),
            new_input: clip_middle(&new.join("\n"), cfg.max_chars),
            output: clip_middle(&output, cfg.max_chars),
        });
    }
    out
}
