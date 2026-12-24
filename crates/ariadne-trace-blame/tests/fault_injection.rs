//! Blame on the reference agent's fault-injection suites: six real runs of one
//! task per fault, every other run with the fault on (captured by
//! adapters/langgraph/scripts/capture_suite.py). The injected step is the
//! known root cause.

use std::collections::BTreeSet;

use ariadne_trace_blame::judge::{JudgeMode, ScriptedJudge};
use ariadne_trace_blame::spectrum::{Formula, Spectrum, SpectrumKey};
use ariadne_trace_blame::{blame, label_outcomes, BlameConfig};
use ariadne_trace_ingest::{build_run_graph, decode, flatten, ContentType};
use ariadne_trace_model::{Outcome, RunGraph};
use ariadne_trace_reverse::metrics::signatures;
use ariadne_trace_reverse::DataflowConfig;
use serde_json::json;

fn suite(bytes: &[u8]) -> Vec<RunGraph> {
    let spans = flatten(&decode(bytes, ContentType::Protobuf).unwrap());
    let traces: BTreeSet<String> = spans.iter().map(|s| s.trace_id.clone()).collect();
    let mut runs: Vec<RunGraph> = traces.iter().map(|t| build_run_graph(t, &spans)).collect();
    runs.sort_by_key(|r| r.run.start_unix_nano);
    label_outcomes(&mut runs, "714000", &DataflowConfig::default());
    runs
}

const SUITES: &[(&str, &[u8], &str)] = &[
    ("wrong_doc", include_bytes!("fixtures/suite_wrong_doc.pb"), "tool:search_docs#0"),
    ("bad_percent", include_bytes!("fixtures/suite_bad_percent.pb"), "llm:ScriptedChatModel#1"),
    ("early_stop", include_bytes!("fixtures/suite_early_stop.pb"), "function:route_after_planner#1"),
];

/// Rank (1-based) of the true cause in each failing run's verdict.
fn ranks(runs: &[RunGraph], truth: &str, sp: Option<&Spectrum>, cfg: &BlameConfig) -> Vec<Option<usize>> {
    runs.iter()
        .filter(|r| r.run.outcome == Outcome::Fail)
        .map(|r| {
            let rep = blame(r, sp, cfg).unwrap();
            let sig = signatures(r);
            rep.verdict.suspects.iter().position(|s| sig[&s.step_id] == truth).map(|i| i + 1)
        })
        .collect()
}

#[test]
fn outcomes_follow_the_injected_fault() {
    for (name, bytes, _) in SUITES {
        let runs = suite(bytes);
        let got: Vec<Outcome> = runs.iter().map(|r| r.run.outcome).collect();
        let want: Vec<Outcome> =
            (0..6).map(|i| if i % 2 == 1 { Outcome::Fail } else { Outcome::Pass }).collect();
        assert_eq!(got, want, "{name}");
    }
}

#[test]
fn output_spectrum_puts_the_injected_step_first() {
    let cfg = BlameConfig { top_k: 0, ..Default::default() };
    for (name, bytes, truth) in SUITES {
        let runs = suite(bytes);
        let sp = Spectrum::build(&runs, SpectrumKey::Output, Formula::Ochiai);
        let r = ranks(&runs, truth, Some(&sp), &cfg);
        println!("{name}: output spectrum ranks {r:?}");
        assert!(r.iter().all(|x| *x == Some(1)), "{name}: {r:?}");
    }
}

#[test]
fn coverage_spectrum_alone_is_weaker() {
    // Every run of wrong_doc and bad_percent takes the same path, so coverage
    // cannot separate them; early_stop changes the path but leaves the cause
    // tied with the steps around it. This documents why the output key exists.
    let cfg = BlameConfig { top_k: 0, ..Default::default() };
    for (name, bytes, truth) in SUITES {
        let runs = suite(bytes);
        let sp = Spectrum::build(&runs, SpectrumKey::Coverage, Formula::Ochiai);
        let r = ranks(&runs, truth, Some(&sp), &cfg);
        println!("{name}: coverage spectrum ranks {r:?}");
        assert!(r.iter().all(std::option::Option::is_some), "the cause is always on the causal path");
    }
}

#[test]
fn rules_alone_catch_the_bad_number() {
    // No spectrum, no judge: only bad_percent leaves a rule trace (0.017 is not
    // in the planner's input), and it lands first.
    let cfg = BlameConfig { top_k: 0, ..Default::default() };
    let runs = suite(SUITES[1].1);
    let r = ranks(&runs, SUITES[1].2, None, &cfg);
    assert!(r.iter().all(|x| *x == Some(1)), "{r:?}");
}

#[test]
fn judge_names_a_step_and_it_outranks_spectrum() {
    // A scripted judge that names step 3 of the rendered path. Judge weight
    // (0.5) beats a full spectrum score (0.35), so its step leads.
    let judge = ScriptedJudge(|_| json!({"agent_name": "-", "step_number": 3, "reason": "picked"}));
    let cfg = BlameConfig { top_k: 0, judge: Some((&judge, JudgeMode::AllAtOnce)), ..Default::default() };
    let runs = suite(SUITES[0].1);
    let sp = Spectrum::build(&runs, SpectrumKey::Output, Formula::Ochiai);
    let failing = runs.iter().find(|r| r.run.outcome == Outcome::Fail).unwrap();
    let rep = blame(failing, Some(&sp), &cfg).unwrap();
    let top = &rep.verdict.suspects[0];
    assert_eq!(top.step_id, rep.path.steps[2]);
    assert_eq!(top.signals["judge"], 1.0);
    assert!(top.evidence.iter().any(|e| e.contains("picked")));
    assert_eq!(rep.signals, vec!["rules", "spectrum", "judge"]);
}
