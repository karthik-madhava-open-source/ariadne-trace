//! Reverse trace and blame from the command line.
//!
//!     ariadne-trace-blame runs --run export.pb [--run ...] [--expect TEXT]
//!         [--spectrum output|coverage|off] [--judge none|anthropic|openai|agentracer]
//!         [--mode all-at-once|step-by-step] [--audit on|off] [--top-k N]
//!         [--cache FILE] [--max-calls N] [--max-usd X]
//!
//!     ariadne-trace-blame bench --data DIR [--judge ...] [--mode ...] [--audit on|off]
//!         [--reference on|off] [--step-base auto|0|1] [--system NAME] [--every K] [--limit N]
//!         [--out predictions.jsonl] [--max-chars N] [--cache FILE] [--max-calls N] [--max-usd X]
//!
//! `runs` blames every failing run (all runs when outcomes are unknown) and
//! prints one JSON report per run: causal path, per-step and rolled-up scores,
//! ranked suspects. `--expect` marks a run as passing when its final output
//! contains TEXT; the spectrum is built from all runs given.
//!
//! `bench` runs blame on a TraceElephant (or Who&When) directory and prints
//! agent, step and top-3 step accuracy. `--out` writes predictions in the
//! TraceElephant evaluation script's JSONL format. `--system` keeps one
//! system's cases, `--every K` keeps every K-th case (a spread-out subset) and
//! `--limit N` the first N. A case the judge cannot answer counts as a miss.
//! `--reference off` hides the correct answer / test outcome from the judge
//! (the "without ground truth" setting of Who&When and TraceElephant).
//!
//!     ariadne-trace-blame table --result NAME=report.json [--result ...]
//!
//! prints bench reports as one markdown table.
//!
//! `--audit on` adds the LLM handoff audit (same judge) as a blame signal and
//! adds the handoffs it finds to the data flow.
//!
//! Judges: `anthropic` reads ANTHROPIC_API_KEY (model ARIADNE_JUDGE_MODEL,
//! default claude-opus-5-5); `openai` calls any OpenAI-compatible endpoint at
//! ARIADNE_JUDGE_BASE_URL with ARIADNE_JUDGE_MODEL; `agentracer` is the same
//! endpoint with AgenTracer's `<answer>agent | step</answer>` reply format, for
//! a self-hosted AgenTracer-style model (all-at-once only, no audit). Judge
//! calls cost money: `--max-calls` (default 50) is a hard cap, `--max-usd`
//! stops once a Claude judge's reported usage reaches X dollars, and `--cache`
//! stores replies so a rerun does not pay twice. Step content is sent to the
//! judge provider. `--judge count` is a free dry run that totals prompt sizes.

use std::collections::BTreeSet;
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;

use ariadne_trace_blame::audit::AuditConfig;
use ariadne_trace_blame::bench::{
    miss, predict, score, traceelephant_line, Accuracy, BenchReport, Prediction,
};
use ariadne_trace_blame::judge::{
    AnthropicJudge, CachedJudge, Judge, JudgeError, JudgeMode, JudgeRequest, OpenAiCompatibleJudge,
    ReplyFormat, RequestKind,
};
use ariadne_trace_blame::render::RenderConfig;
use ariadne_trace_blame::spectrum::{Formula, Spectrum, SpectrumKey};
use ariadne_trace_blame::traceelephant::{detect_step_base, load_dir};
use ariadne_trace_blame::BlameError;
use ariadne_trace_blame::{blame, label_outcomes, BlameConfig};
use ariadne_trace_ingest::{build_run_graph, decode, flatten, ContentType};
use ariadne_trace_model::{Outcome, RunGraph};
use ariadne_trace_reverse::DataflowConfig;

const USAGE: &str = "usage: ariadne-trace-blame runs --run <file>... [--expect TEXT] [--spectrum output|coverage|off] \
[--judge none|count|anthropic|openai|agentracer] [--mode all-at-once|step-by-step] [--audit on|off] [--top-k N] \
[--cache FILE] [--max-calls N] [--max-usd X]\n       \
ariadne-trace-blame bench --data <dir> [--judge ...] [--mode ...] [--audit on|off] [--reference on|off] [--step-base auto|0|1] \
[--system NAME] [--every K] [--limit N] [--out FILE] [--max-chars N] [--cache FILE] [--max-calls N] [--max-usd X]\n       \
ariadne-trace-blame table --result NAME=report.json [--result ...]";

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("ariadne-trace-blame: {e}\n{USAGE}");
            ExitCode::FAILURE
        }
    }
}

#[derive(Default)]
struct Args {
    runs: Vec<PathBuf>,
    expect: Option<String>,
    spectrum: Option<String>,
    judge: Option<String>,
    mode: Option<String>,
    top_k: Option<usize>,
    cache: Option<PathBuf>,
    max_calls: Option<usize>,
    data: Option<PathBuf>,
    step_base: Option<String>,
    limit: Option<usize>,
    out: Option<PathBuf>,
    max_chars: Option<usize>,
    audit: bool,
    max_usd: Option<f64>,
    system: Option<String>,
    every: Option<usize>,
    no_reference: bool,
    results: Vec<(String, PathBuf)>,
}

fn parse(mut it: impl Iterator<Item = String>) -> Result<Args, String> {
    let mut a = Args::default();
    while let Some(k) = it.next() {
        let mut val = || it.next().ok_or(format!("{k} needs a value"));
        let num = |v: String| v.parse::<usize>().map_err(|e| format!("{v}: {e}"));
        match k.as_str() {
            "--run" => a.runs.push(val()?.into()),
            "--expect" => a.expect = Some(val()?),
            "--spectrum" => a.spectrum = Some(val()?),
            "--judge" => a.judge = Some(val()?),
            "--mode" => a.mode = Some(val()?),
            "--top-k" => a.top_k = Some(num(val()?)?),
            "--cache" => a.cache = Some(val()?.into()),
            "--max-calls" => a.max_calls = Some(num(val()?)?),
            "--data" => a.data = Some(val()?.into()),
            "--step-base" => a.step_base = Some(val()?),
            "--limit" => a.limit = Some(num(val()?)?),
            "--out" => a.out = Some(val()?.into()),
            "--max-chars" => a.max_chars = Some(num(val()?)?),
            "--audit" => {
                a.audit = match val()?.as_str() {
                    "on" => true,
                    "off" => false,
                    v => return Err(format!("--audit takes on or off, not {v}")),
                }
            }
            "--max-usd" => {
                let v = val()?;
                a.max_usd = Some(v.parse::<f64>().map_err(|e| format!("{v}: {e}"))?)
            }
            "--system" => a.system = Some(val()?),
            "--reference" => {
                a.no_reference = match val()?.as_str() {
                    "on" => false,
                    "off" => true,
                    v => return Err(format!("--reference takes on or off, not {v}")),
                }
            }
            "--result" => {
                let v = val()?;
                let (name, file) = v.split_once('=').ok_or(format!("--result takes NAME=FILE, not {v}"))?;
                a.results.push((name.to_string(), file.into()));
            }
            "--every" => a.every = Some(num(val()?)?.max(1)),
            other => return Err(format!("unknown argument {other}")),
        }
    }
    Ok(a)
}

fn run() -> Result<(), String> {
    let mut it = std::env::args().skip(1);
    let cmd = it.next().ok_or("missing command")?;
    let a = parse(it)?;
    let judge: Option<Box<dyn Judge>> = match a.judge.as_deref().unwrap_or("none") {
        "none" => None,
        "anthropic" => Some(Box::new(cached(AnthropicJudge::from_env()?, &a)?)),
        "openai" => Some(Box::new(cached(OpenAiCompatibleJudge::from_env()?, &a)?)),
        "count" => Some(Box::new(CountingJudge)),
        "agentracer" => {
            let mut j = OpenAiCompatibleJudge::from_env()?;
            j.format = ReplyFormat::AnswerTag;
            j.max_tokens.get_or_insert(8192);
            Some(Box::new(cached(j, &a)?))
        }
        other => return Err(format!("unknown judge {other}")),
    };
    let mode = match a.mode.as_deref().unwrap_or("all-at-once") {
        "all-at-once" => JudgeMode::AllAtOnce,
        "step-by-step" => JudgeMode::StepByStep,
        other => return Err(format!("unknown mode {other}")),
    };
    if a.judge.as_deref() == Some("agentracer") && (mode != JudgeMode::AllAtOnce || a.audit) {
        return Err(
            "the agentracer judge answers all-at-once only: drop --mode step-by-step and --audit".into()
        );
    }
    if a.audit && judge.is_none() {
        return Err("--audit on needs a judge".into());
    }
    let render = RenderConfig { max_chars: a.max_chars.unwrap_or(RenderConfig::default().max_chars) };
    let j = judge.as_deref();
    let audit = j.filter(|_| a.audit).map(|j| (j, AuditConfig::default()));
    let res = match cmd.as_str() {
        "table" => cmd_table(&a),
        "runs" => cmd_runs(&a, j.map(|j| (j, mode)), audit, render),
        "bench" => cmd_bench(&a, j.map(|j| (j, mode)), audit, render),
        other => Err(format!("unknown command {other}")),
    };
    if let Some(c) = j.filter(|_| a.judge.as_deref() == Some("count")) {
        let _ = c;
        let (calls, chars) = COUNTED.lock().map(|g| *g).unwrap_or_default();
        eprintln!(
            "dry run: {calls} judge calls, {chars} prompt characters (about {} input tokens at 4 characters per token)",
            chars / 4
        );
    }
    if let Some(usd) = j.and_then(ariadne_trace_blame::judge::Judge::spent_usd) {
        eprintln!("judge spend this run: ${usd:.2}");
    }
    res
}

fn cached<J: Judge>(j: J, a: &Args) -> Result<CachedJudge<J>, String> {
    let max = a.max_calls.unwrap_or(50);
    eprintln!(
        "judge {} (at most {max} paid calls{}{})",
        j.id(),
        a.max_usd.map(|u| format!(", at most ${u:.2}")).unwrap_or_default(),
        a.cache.as_ref().map(|c| format!(", cache {}", c.display())).unwrap_or_default()
    );
    let mut c = CachedJudge::new(j, a.cache.as_deref(), max).map_err(|e| e.to_string())?;
    c.budget.max_usd = a.max_usd;
    Ok(c)
}

fn load_runs(paths: &[PathBuf]) -> Result<Vec<RunGraph>, String> {
    let mut out = Vec::new();
    for p in paths {
        let bytes = std::fs::read(p).map_err(|e| format!("{}: {e}", p.display()))?;
        if let Ok(g) = serde_json::from_slice::<RunGraph>(&bytes) {
            out.push(g);
            continue;
        }
        let ct = if p.extension().is_some_and(|e| e == "json") {
            ContentType::Json
        } else {
            ContentType::Protobuf
        };
        let spans = flatten(&decode(&bytes, ct).map_err(|e| format!("{}: {e}", p.display()))?);
        let traces: BTreeSet<String> = spans.iter().map(|s| s.trace_id.clone()).collect();
        out.extend(traces.iter().map(|t| build_run_graph(t, &spans)));
    }
    out.sort_by_key(|r| r.run.start_unix_nano);
    Ok(out)
}

fn cmd_runs(
    a: &Args,
    judge: Option<(&dyn Judge, JudgeMode)>,
    audit: Option<(&dyn Judge, AuditConfig)>,
    render: RenderConfig,
) -> Result<(), String> {
    if a.runs.is_empty() {
        return Err("--run is required".into());
    }
    let mut runs = load_runs(&a.runs)?;
    if let Some(e) = &a.expect {
        label_outcomes(&mut runs, e, &DataflowConfig::default());
    }
    let key = match a.spectrum.as_deref().unwrap_or("output") {
        "output" => Some(SpectrumKey::Output),
        "coverage" => Some(SpectrumKey::Coverage),
        "off" => None,
        other => return Err(format!("unknown spectrum {other}")),
    };
    let sp = key.map(|k| Spectrum::build(&runs, k, Formula::Ochiai));
    let any_fail = runs.iter().any(|r| r.run.outcome == Outcome::Fail);
    let cfg = BlameConfig { judge, audit, render, top_k: a.top_k.unwrap_or(5), ..Default::default() };
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    for r in runs.iter().filter(|r| !any_fail || r.run.outcome == Outcome::Fail) {
        let rep = blame(r, sp.as_ref(), &cfg).map_err(|e| format!("run {}: {e}", r.run.id))?;
        let top = rep.verdict.suspects.first();
        eprintln!(
            "run {} ({:?}): {} steps on path, {} pruned; top suspect {} {:.2}",
            r.run.id,
            r.run.outcome,
            rep.path.steps.len(),
            rep.path.pruned.len(),
            top.and_then(|s| r.step(&s.step_id))
                .map(|s| format!("{:?} {}", s.kind, s.tool_name.as_deref().unwrap_or(&s.name)))
                .unwrap_or("-".into()),
            top.map_or(0.0, |s| s.confidence),
        );
        writeln!(out, "{}", serde_json::to_string(&rep).unwrap()).map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn cmd_bench(
    a: &Args,
    judge: Option<(&dyn Judge, JudgeMode)>,
    audit: Option<(&dyn Judge, AuditConfig)>,
    render: RenderConfig,
) -> Result<(), String> {
    let dir = a.data.as_ref().ok_or("--data is required")?;
    let mut cases = load_dir(dir)?;
    if let Some(s) = &a.system {
        cases.retain(|c| c.system.as_deref() == Some(s.as_str()));
    }
    if let Some(k) = a.every {
        cases = cases.into_iter().step_by(k).collect();
    }
    if a.no_reference {
        for c in &mut cases {
            c.task.expected = None;
        }
    }
    if let Some(n) = a.limit {
        cases.truncate(n);
    }
    if cases.is_empty() {
        return Err(format!("no labelled cases under {}", dir.display()));
    }
    let (auto, counts) = detect_step_base(&cases);
    let base = match a.step_base.as_deref().unwrap_or("auto") {
        "auto" => auto,
        "0" => 0,
        "1" => 1,
        other => return Err(format!("unknown step base {other}")),
    };
    eprintln!(
        "{} cases; labelled agent matches the record's agent for {} cases counting steps from 0, {} from 1; using {base}",
        cases.len(),
        counts[0],
        counts[1]
    );
    if judge.is_none() {
        eprintln!("no judge: offline rule baseline only (pass --judge to run the LLM judge)");
    }
    let mut preds: Vec<Prediction> = Vec::new();
    let mut out = a.out.as_ref().map(std::fs::File::create).transpose().map_err(|e| e.to_string())?;
    for (i, c) in cases.iter().enumerate() {
        let p = match predict(c, base, judge, audit, render) {
            Ok((p, _)) => p,
            Err(BlameError::Judge(JudgeError::BudgetExhausted)) => {
                eprintln!(
                    "case {} ({}): judge budget spent; stopping, scoring the {} cases done",
                    i + 1,
                    c.task_id,
                    preds.len()
                );
                break;
            }
            Err(e) => {
                eprintln!("case {} ({}): {e}; scored as a miss", i + 1, c.task_id);
                miss(c)
            }
        };
        if let Some(f) = out.as_mut() {
            writeln!(f, "{}", traceelephant_line(&p)).map_err(|e| e.to_string())?;
        }
        preds.push(p);
        if (i + 1) % 10 == 0 {
            eprintln!("{}/{} done", i + 1, cases.len());
        }
    }
    let report = score(&preds);
    println!("{}", serde_json::to_string_pretty(&report).unwrap());
    eprintln!(
        "overall over {} cases: agent {:.1}%, step {:.1}%, step top-3 {:.1}%",
        report.overall.n,
        report.overall.agent * 100.0,
        report.overall.step * 100.0,
        report.overall.step_top3 * 100.0
    );
    Ok(())
}

/// Markdown table of bench reports (the JSON `bench` prints), one row per
/// result and system: `table --result "NAME=report.json" ...`.
fn cmd_table(a: &Args) -> Result<(), String> {
    if a.results.is_empty() {
        return Err("--result NAME=FILE is required".into());
    }
    println!("| Run | System | Cases | Agent % | Step % | Step top-3 % |\n|---|---|---|---|---|---|");
    for (name, file) in &a.results {
        let text = std::fs::read_to_string(file).map_err(|e| format!("{}: {e}", file.display()))?;
        let rep: BenchReport = serde_json::from_str(&text).map_err(|e| format!("{}: {e}", file.display()))?;
        let mut rows: Vec<(&str, &Accuracy)> = rep.per_system.iter().map(|(k, v)| (k.as_str(), v)).collect();
        if rows.len() > 1 {
            rows.push(("all", &rep.overall));
        }
        for (sys, acc) in rows {
            println!(
                "| {name} | {sys} | {} | {:.1} | {:.1} | {:.1} |",
                acc.n,
                acc.agent * 100.0,
                acc.step * 100.0,
                acc.step_top3 * 100.0
            );
        }
    }
    Ok(())
}

static COUNTED: std::sync::Mutex<(usize, usize)> = std::sync::Mutex::new((0, 0));

/// `--judge count`: a free dry run that answers every request with an empty
/// verdict and totals the prompt size, to estimate a paid run's input tokens.
#[derive(Default)]
struct CountingJudge;

impl Judge for CountingJudge {
    fn id(&self) -> String {
        "count".into()
    }
    fn ask(&self, req: &JudgeRequest) -> Result<serde_json::Value, JudgeError> {
        if let Ok(mut g) = COUNTED.lock() {
            g.0 += 1;
            g.1 += req.system.len() + req.user.len();
        }
        Ok(match req.kind {
            RequestKind::AllAtOnce => serde_json::json!({"agent_name": "", "step_number": 0, "reason": ""}),
            RequestKind::StepCheck => serde_json::json!({"decisive_error": false, "reason": ""}),
            RequestKind::HandoffAudit => serde_json::json!({"handoffs": []}),
        })
    }
}
