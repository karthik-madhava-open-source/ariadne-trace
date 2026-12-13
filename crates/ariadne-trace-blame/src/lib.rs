//! Blame: rank the steps most likely to have caused a bad output.
//!
//! Signals, each in [0, 1], over the steps on the output's causal path:
//!
//! - `judge` ([`judge`]): an LLM judge names the decisive step (all at once or
//!   step by step).
//! - `spectrum` ([`spectrum`]): across runs of the same task, steps seen more
//!   in failing runs than passing ones.
//! - `rules`: the free per-step rule evaluators from `ariadne-trace-reverse`
//!   (tool errors, arguments that differ from the request, numbers not found
//!   in the step's input), as `1 - lowest score`.
//! - `audit` ([`audit`]): an LLM handoff audit labels how each step used its
//!   sources (BLADE style); a breach points at the consumer, an inherited or
//!   repaired error at the source. Handoffs it finds that the matchers missed
//!   are added to the data flow before the causal path is walked.
//! - `counterfactual`: reserved for replay (step 4 of the plan).
//!
//! [`blame`] combines the signals present into one confidence per step, a
//! weighted mean over the signals that ran (rules count only when they fire:
//! a passed rule is not evidence of innocence), and returns a ranked
//! [`Verdict`]. A step fed by a comparably suspicious upstream step is
//! discounted (it is more likely a symptom), and ties go to the earlier step:
//! the first divergence is the likelier cause.
//!
//! [`traceelephant`] loads the TraceElephant and Who&When benchmarks and
//! [`bench`] scores verdicts against their labels.

pub mod audit;
pub mod bench;
pub mod judge;
pub mod render;
pub mod spectrum;
pub mod traceelephant;

use std::collections::{BTreeMap, HashMap};

use ariadne_trace_model::{Outcome, RunGraph, Score, ScoreTarget, Suspect, Verdict};
use ariadne_trace_reverse::path::{causal_path, trace_run};
use ariadne_trace_reverse::{
    dataflow::infer_feeds_indexed, default_evaluators, score_steps, CausalPath, DataflowConfig, EvalContext,
    PathConfig, RunIndex,
};
use serde::Serialize;

use audit::{audit, AuditConfig, AuditReport};
use judge::{run_judge, Judge, JudgeError, JudgeFinding, JudgeMode, TaskContext};
use render::{render, RenderConfig};
use spectrum::Spectrum;

#[derive(Debug, Clone, Copy)]
pub struct Weights {
    pub judge: f64,
    pub audit: f64,
    pub spectrum: f64,
    pub rules: f64,
}

impl Default for Weights {
    fn default() -> Self {
        Self { judge: 0.5, audit: 0.35, spectrum: 0.35, rules: 0.15 }
    }
}

pub struct BlameConfig<'a> {
    pub dataflow: DataflowConfig<'a>,
    pub path: PathConfig,
    pub weights: Weights,
    pub judge: Option<(&'a dyn Judge, JudgeMode)>,
    /// LLM handoff audit (may use the same judge).
    pub audit: Option<(&'a dyn Judge, AuditConfig)>,
    pub render: RenderConfig,
    pub task: TaskContext,
    /// Suspects returned (0 = all steps on the path).
    pub top_k: usize,
    /// Blame every non-container step instead of only the causal path. For
    /// logs without step inputs (Who&When), where data flow cannot be seen.
    pub whole_run: bool,
    /// Multiplier for a step fed (directly or not) by a suspicious upstream
    /// step: one scoring at least 0.5 and at least `upstream_ratio` times this
    /// step's own score.
    pub upstream_discount: f64,
    pub upstream_ratio: f64,
}

impl Default for BlameConfig<'_> {
    fn default() -> Self {
        Self {
            dataflow: DataflowConfig::default(),
            path: PathConfig::default(),
            weights: Weights::default(),
            judge: None,
            audit: None,
            render: RenderConfig::default(),
            task: TaskContext::default(),
            top_k: 5,
            whole_run: false,
            upstream_discount: 0.8,
            upstream_ratio: 0.75,
        }
    }
}

/// Everything blame produced for one run.
#[derive(Debug, Clone, Serialize)]
pub struct BlameReport {
    pub verdict: Verdict,
    pub path: CausalPath,
    pub scores: Vec<Score>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub judge: Option<JudgeFinding>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audit: Option<AuditReport>,
    /// Signals that ran.
    pub signals: Vec<String>,
}

#[derive(Debug)]
pub enum BlameError {
    NoSteps,
    Judge(JudgeError),
}

impl std::fmt::Display for BlameError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BlameError::NoSteps => write!(f, "run has no steps to blame"),
            BlameError::Judge(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for BlameError {}

/// Traces the run's final output back, scores the path, and ranks suspects.
/// `spectrum` should be built from other runs of the same task (it may include
/// this run).
pub fn blame(
    run: &RunGraph,
    spectrum: Option<&Spectrum>,
    cfg: &BlameConfig,
) -> Result<BlameReport, BlameError> {
    let ix = RunIndex::new(run, cfg.dataflow.min_unit_len);
    let mut feeds = infer_feeds_indexed(&ix, &cfg.dataflow);
    let mut path = causal_path(&ix, &feeds, None, cfg.path).ok_or(BlameError::NoSteps)?;

    // Handoff audit: label how each step on the path used its sources, and
    // add the handoffs the matchers missed before walking the path again.
    let mut audit_rep = None;
    if let Some((judge, acfg)) = cfg.audit {
        let mut order: Vec<&ariadne_trace_model::Step> =
            run.steps.iter().filter(|s| !ix.is_container(&s.id)).collect();
        order.sort_by_key(|s| (s.start_unix_nano, ix.pos[s.id.as_str()]));
        let order: Vec<String> = order.into_iter().map(|s| s.id.clone()).collect();
        let consumers = if cfg.whole_run { order.clone() } else { path.steps.clone() };
        let acfg = AuditConfig { render: cfg.render, ..acfg };
        let rep =
            audit(judge, &cfg.task, run, &order, &consumers, &feeds, acfg).map_err(BlameError::Judge)?;
        if !rep.added.is_empty() {
            feeds.extend(rep.added.iter().cloned());
            path = causal_path(&ix, &feeds, Some(&path.target), cfg.path).ok_or(BlameError::NoSteps)?;
        }
        audit_rep = Some(rep);
    }
    if cfg.whole_run {
        path.steps = run.steps.iter().map(|s| s.id.clone()).filter(|id| !ix.is_container(id)).collect();
        path.pruned.clear();
    }
    let ctx = EvalContext { ix: &ix, feeds: &feeds, path: Some(&path) };
    let evaluators = default_evaluators();
    let scores = score_steps(&ctx, &evaluators);
    let measurements: Vec<&str> =
        evaluators.iter().filter(|e| e.is_measurement()).map(|e| e.name()).collect();

    let mut sig: BTreeMap<&str, BTreeMap<String, f64>> = BTreeMap::new();
    let mut evidence: HashMap<&str, Vec<String>> = HashMap::new();
    let mut signals = Vec::new();

    // Rules.
    signals.push("rules".to_string());
    for id in &path.steps {
        let mine: Vec<&Score> = scores
            .iter()
            .filter(|s| {
                s.target == ScoreTarget::Step(id.clone()) && !measurements.contains(&s.evaluator.as_str())
            })
            .collect();
        let low = mine.iter().map(|s| s.value).fold(1.0_f64, f64::min);
        sig.entry(id).or_default().insert("rules".into(), 1.0 - low);
        for s in mine.iter().filter(|s| s.value < 1.0) {
            evidence.entry(id).or_default().push(format!(
                "rule {} = {:.2}{}",
                s.evaluator,
                s.value,
                s.rationale.as_deref().map(|r| format!(": {r}")).unwrap_or_default()
            ));
        }
    }

    // Spectrum.
    if let Some(sp) = spectrum.filter(|s| s.usable()) {
        signals.push("spectrum".into());
        let by_step = sp.scores_for(run);
        for id in &path.steps {
            let v = by_step.get(id).copied().unwrap_or(0.0);
            sig.entry(id).or_default().insert("spectrum".into(), v);
            if v > 0.5 {
                evidence.entry(id).or_default().push(format!(
                    "spectrum {:.2} over {} failing / {} passing runs",
                    v, sp.total_fail, sp.total_pass
                ));
            }
        }
    }

    // Audit.
    if let Some(rep) = &audit_rep {
        signals.push("audit".into());
        let by_step = rep.signal();
        for id in &path.steps {
            let (v, why) = by_step.get(id).cloned().unwrap_or_default();
            sig.entry(id).or_default().insert("audit".into(), v);
            evidence.entry(id).or_default().extend(why);
        }
    }

    // Judge.
    let mut finding = None;
    if let Some((judge, mode)) = cfg.judge {
        signals.push("judge".into());
        let rendered = render(run, &path.steps, cfg.render);
        let f = run_judge(judge, mode, &cfg.task, &rendered).map_err(BlameError::Judge)?;
        for id in &path.steps {
            sig.entry(id).or_default().insert("judge".into(), 0.0);
        }
        for (i, w, reason) in &f.flagged {
            let id = path.steps[*i].as_str();
            sig.entry(id).or_default().insert("judge".into(), *w);
            evidence.entry(id).or_default().push(format!("judge ({mode:?}): {reason}"));
        }
        finding = Some(f);
    }

    let w = |name: &str| match name {
        "judge" => cfg.weights.judge,
        "audit" => cfg.weights.audit,
        "spectrum" => cfg.weights.spectrum,
        "rules" => cfg.weights.rules,
        _ => 0.0,
    };
    // Rules are one-sided: a failed rule is evidence against a step, a passed
    // rule is not evidence for it, so rules count only when they fire.
    let combine = |s: &BTreeMap<String, f64>| {
        let used: Vec<(&String, &f64)> =
            s.iter().filter(|(k, v)| k.as_str() != "rules" || **v > 0.0).collect();
        let total_w: f64 = used.iter().map(|(k, _)| w(k)).sum();
        if total_w > 0.0 {
            used.iter().map(|(k, v)| w(k) * **v).sum::<f64>() / total_w
        } else {
            0.0
        }
    };
    let pre: HashMap<&str, f64> = path
        .steps
        .iter()
        .map(|id| (id.as_str(), combine(sig.get(id.as_str()).unwrap_or(&BTreeMap::new()))))
        .collect();

    // A step whose input came from a step at least as suspicious is more
    // likely a symptom than the cause: discount it.
    let mut feeders: HashMap<&str, Vec<&str>> = HashMap::new();
    for e in &path.edges {
        feeders.entry(e.to.as_str()).or_default().push(e.from.as_str());
    }
    let upstream_max = |id: &str| -> Option<(&str, f64)> {
        let mut seen = std::collections::HashSet::new();
        // Edges into the step and into the containers holding it (a router's
        // choice of graph node feeds every step inside that node).
        let mut stack: Vec<&str> = std::iter::once(id)
            .chain(ix.ancestors(id))
            .flat_map(|x| feeders.get(x).cloned().unwrap_or_default())
            .collect();
        let mut best: Option<(&str, f64)> = None;
        while let Some(x) = stack.pop() {
            if !seen.insert(x) || x == id {
                continue;
            }
            if let Some(&c) = pre.get(x) {
                if best.is_none_or(|(_, b)| c > b) {
                    best = Some((x, c));
                }
            }
            for y in std::iter::once(x).chain(ix.ancestors(x)) {
                stack.extend(feeders.get(y).cloned().unwrap_or_default());
            }
        }
        best
    };

    let order: HashMap<&str, usize> = path.steps.iter().enumerate().map(|(i, s)| (s.as_str(), i)).collect();
    let mut suspects: Vec<Suspect> = path
        .steps
        .iter()
        .map(|id| {
            let s = sig.remove(id.as_str()).unwrap_or_default();
            let mut conf = pre[id.as_str()];
            let mut ev = evidence.remove(id.as_str()).unwrap_or_default();
            if let Some((up, c)) =
                upstream_max(id).filter(|(_, c)| conf > 0.0 && *c >= 0.5 && *c >= cfg.upstream_ratio * conf)
            {
                conf *= cfg.upstream_discount;
                ev.push(format!(
                    "input came from suspicious step {up} ({c:.2}); likely a symptom, discounted"
                ));
            }
            Suspect {
                step_id: id.clone(),
                agent: run.step(id).and_then(|st| st.agent.clone()),
                confidence: (conf * 1000.0).round() / 1000.0,
                signals: s,
                evidence: ev,
            }
        })
        .collect();
    suspects.sort_by(|a, b| {
        b.confidence.total_cmp(&a.confidence).then(order[a.step_id.as_str()].cmp(&order[b.step_id.as_str()]))
    });
    if cfg.top_k > 0 {
        suspects.truncate(cfg.top_k);
    }

    let mut all_scores = scores.clone();
    all_scores.extend(ariadne_trace_reverse::rollup(run, &scores, &measurements));
    Ok(BlameReport {
        verdict: Verdict { id: format!("verdict:{}", run.run.id), run_id: run.run.id.clone(), suspects },
        path,
        scores: all_scores,
        judge: finding,
        audit: audit_rep,
        signals,
    })
}

/// Reference evaluator: sets each run's outcome by whether its final output
/// (the causal-path target's output) contains `expected`.
pub fn label_outcomes(runs: &mut [RunGraph], expected: &str, df: &DataflowConfig) {
    let want = ariadne_trace_reverse::text::normalise(expected);
    for r in runs.iter_mut() {
        let (_, path) = trace_run(r, df, PathConfig::default());
        let out = path.and_then(|p| r.step(&p.target).and_then(|s| s.output.clone()));
        let text = ariadne_trace_reverse::text::Payload::parse(out.as_deref(), 1).text;
        r.run.outcome = if text.contains(&want) { Outcome::Pass } else { Outcome::Fail };
    }
}
