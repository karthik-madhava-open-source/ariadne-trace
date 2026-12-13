//! Reverse trace of the LangGraph reference agent's real captured run, checked
//! against hand labels (adapters/langgraph/reference_agent/reverse_labels.json).

use std::collections::BTreeMap;

use ariadne_trace_ingest::{build_run_graph, decode, flatten, ContentType};
use ariadne_trace_model::{RunGraph, ScoreTarget};
use ariadne_trace_reverse::metrics::{evaluate_edges, signatures, EdgeLabels};
use ariadne_trace_reverse::path::trace_run;
use ariadne_trace_reverse::{
    default_evaluators, score_steps, DataflowConfig, EvalContext, PathConfig, RunIndex,
};
use serde::Deserialize;

fn run(bytes: &[u8]) -> RunGraph {
    let spans = flatten(&decode(bytes, ContentType::Protobuf).unwrap());
    build_run_graph(&spans[0].trace_id, &spans)
}

#[derive(Deserialize)]
struct LabelFile {
    runs: BTreeMap<String, EdgeLabels>,
}

fn labels() -> LabelFile {
    let p =
        concat!(env!("CARGO_MANIFEST_DIR"), "/../../adapters/langgraph/reference_agent/reverse_labels.json");
    serde_json::from_slice(&std::fs::read(p).unwrap()).unwrap()
}

#[test]
fn feeds_edges_match_hand_labels() {
    let g = run(include_bytes!("../../ariadne-trace-ingest/tests/fixtures/openinference_langgraph.pb"));
    let (feeds, path) = trace_run(&g, &DataflowConfig::default(), PathConfig::default());
    let want = &labels().runs["revenue"];
    let r = evaluate_edges(&g, &feeds, want);
    println!(
        "precision {:.3} recall {:.3} fp {:?} fn {:?}",
        r.precision, r.recall, r.false_positive, r.false_negative
    );
    assert_eq!(r.precision, 1.0, "false positives: {:?}", r.false_positive);
    assert_eq!(r.recall, 1.0, "false negatives: {:?}", r.false_negative);

    let sig = signatures(&g);
    let p = path.unwrap();
    assert_eq!(sig[&p.target], "llm:ScriptedChatModel#3", "the writer's model call produced the answer");
    let got: Vec<&String> = p.steps.iter().map(|s| &sig[s]).collect();
    let want_path: Vec<&String> = want.path.iter().collect();
    assert_eq!(got, want_path);
    assert!(p.pruned.is_empty());
}

#[test]
fn rule_scores_on_the_reference_run_are_clean() {
    let g = run(include_bytes!("../../ariadne-trace-ingest/tests/fixtures/openinference_langgraph.pb"));
    let df = DataflowConfig::default();
    let (feeds, path) = trace_run(&g, &df, PathConfig::default());
    let ix = RunIndex::new(&g, df.min_unit_len);
    let path = path.unwrap();
    let ctx = EvalContext { ix: &ix, feeds: &feeds, path: Some(&path) };
    let scores = score_steps(&ctx, &default_evaluators());
    let sig = signatures(&g);
    let by = |ev: &str| -> Vec<(String, f64)> {
        scores
            .iter()
            .filter(|s| s.evaluator == ev)
            .map(|s| match &s.target {
                ScoreTarget::Step(id) => (sig[id].clone(), s.value),
                _ => unreachable!(),
            })
            .collect()
    };
    assert_eq!(
        by("tool_success"),
        vec![("tool:search_docs#0".into(), 1.0), ("tool:calculator#0".into(), 1.0)]
    );
    assert_eq!(by("tool_args_match_request").len(), 2);
    assert!(by("tool_args_match_request").iter().all(|(_, v)| *v == 1.0));
    // The planner turns "17%" into 0.17; the writer states 714000 (the
    // calculator result) and quotes the report.
    assert_eq!(
        by("numeric_grounding"),
        vec![("llm:ScriptedChatModel#1".into(), 1.0), ("llm:ScriptedChatModel#3".into(), 1.0)]
    );
}
