//! Scores verdicts against labelled failures (TraceElephant, Who&When, our
//! fault-injection suites).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// One labelled failure and what blame said about it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Prediction {
    pub task_id: String,
    #[serde(default)]
    pub system: Option<String>,
    pub label_agent: String,
    /// Label step, in the benchmark's own numbering.
    pub label_step: i64,
    pub predicted_agent: String,
    /// Ranked predicted steps, best first, in the benchmark's numbering.
    pub predicted_steps: Vec<i64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Accuracy {
    pub n: usize,
    pub agent: f64,
    pub step: f64,
    pub step_top3: f64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BenchReport {
    pub overall: Accuracy,
    pub per_system: BTreeMap<String, Accuracy>,
}

fn norm_agent(s: &str) -> String {
    s.trim().to_lowercase()
}

fn acc(ps: &[&Prediction]) -> Accuracy {
    let n = ps.len();
    if n == 0 {
        return Accuracy::default();
    }
    let f = |c: usize| c as f64 / n as f64;
    Accuracy {
        n,
        agent: f(ps.iter().filter(|p| norm_agent(&p.predicted_agent) == norm_agent(&p.label_agent)).count()),
        step: f(ps.iter().filter(|p| p.predicted_steps.first() == Some(&p.label_step)).count()),
        step_top3: f(ps
            .iter()
            .filter(|p| p.predicted_steps.iter().take(3).any(|s| *s == p.label_step))
            .count()),
    }
}

/// Agent-level accuracy (exact, case-insensitive), step-level accuracy (top 1)
/// and top-3 step accuracy, overall and per system.
pub fn score(preds: &[Prediction]) -> BenchReport {
    let all: Vec<&Prediction> = preds.iter().collect();
    let mut by: BTreeMap<String, Vec<&Prediction>> = BTreeMap::new();
    for p in preds {
        by.entry(p.system.clone().unwrap_or_else(|| "-".into())).or_default().push(p);
    }
    BenchReport { overall: acc(&all), per_system: by.into_iter().map(|(k, v)| (k, acc(&v))).collect() }
}

use crate::audit::AuditConfig;
use crate::judge::{Judge, JudgeMode};
use crate::render::RenderConfig;
use crate::traceelephant::Case;
use crate::{blame, BlameConfig, BlameError, BlameReport};

/// Blames one benchmark case and maps the verdict to the benchmark's step
/// numbering (`base` 0 or 1). Logs without inputs are blamed over the whole
/// run, since their data flow cannot be seen.
pub fn predict(
    case: &Case,
    base: i64,
    judge: Option<(&dyn Judge, JudgeMode)>,
    audit: Option<(&dyn Judge, AuditConfig)>,
    render: RenderConfig,
) -> Result<(Prediction, BlameReport), BlameError> {
    let cfg = BlameConfig {
        judge,
        audit,
        render,
        task: case.task.clone(),
        top_k: 0,
        whole_run: !case.has_inputs,
        ..Default::default()
    };
    let rep = blame(&case.run, None, &cfg)?;
    let mut steps: Vec<i64> = Vec::new();
    for s in &rep.verdict.suspects {
        if let Some(i) = case.record_of(&s.step_id) {
            let n = i as i64 + base;
            if !steps.contains(&n) {
                steps.push(n);
            }
        }
    }
    let agent = rep
        .verdict
        .suspects
        .first()
        .and_then(|s| s.agent.clone())
        .or_else(|| rep.judge.as_ref().and_then(|j| j.agent.clone()))
        .unwrap_or_default();
    Ok((
        Prediction {
            task_id: case.task_id.clone(),
            system: case.system.clone(),
            label_agent: case.mistake_agent.clone(),
            label_step: case.mistake_step,
            predicted_agent: agent,
            predicted_steps: steps,
        },
        rep,
    ))
}

/// A case the judge could not answer (a refusal or an unreadable reply):
/// scored as a miss rather than dropped, so accuracy is over every case.
pub fn miss(case: &Case) -> Prediction {
    Prediction {
        task_id: case.task_id.clone(),
        system: case.system.clone(),
        label_agent: case.mistake_agent.clone(),
        label_step: case.mistake_step,
        predicted_agent: String::new(),
        predicted_steps: Vec::new(),
    }
}

/// One line of the TraceElephant evaluation script's prediction file
/// (`code/trace_locate/evaluate.py`), so results can be checked with their tool.
pub fn traceelephant_line(p: &Prediction) -> String {
    serde_json::json!({
        "task_id": p.task_id,
        "predicted_agent": p.predicted_agent,
        "predicted_step": p.predicted_steps.first().map(std::string::ToString::to_string).unwrap_or_default(),
    })
    .to_string()
}
