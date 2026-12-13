//! TraceElephant loader and benchmark scoring on a hand-written sample in the
//! dataset's layout (tests/fixtures/traceelephant_sample; not real data).

use std::path::Path;

use ariadne_trace_blame::bench::{predict, score, traceelephant_line};
use ariadne_trace_blame::judge::{JudgeMode, ScriptedJudge};
use ariadne_trace_blame::render::RenderConfig;
use ariadne_trace_blame::traceelephant::{detect_step_base, load_dir};
use serde_json::json;

fn cases() -> Vec<ariadne_trace_blame::traceelephant::Case> {
    load_dir(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/traceelephant_sample")).unwrap()
}

#[test]
fn loads_layout_and_detects_step_base() {
    let cs = cases();
    assert_eq!(cs.len(), 2);
    let eiffel = cs.iter().find(|c| c.task_id == "task_eiffel").unwrap();
    assert_eq!(eiffel.system.as_deref(), Some("Captain-Agent"));
    assert_eq!(eiffel.records.len(), 4);
    assert!(eiffel.has_inputs);
    assert_eq!(eiffel.task.expected.as_deref(), Some("correct answer: 1889"));
    let s2 = eiffel.run.step(&eiffel.records[1]).unwrap();
    assert!(s2.output.as_deref().unwrap().starts_with("Search result: a fan page"));
    let fib = cs.iter().find(|c| c.task_id == "task_fib").unwrap();
    let tool = fib.run.step("s0002.tool").unwrap();
    assert!(tool.error);
    assert_eq!(fib.record_of("s0002.tool"), Some(1));
    assert_eq!(detect_step_base(&cs), (1, [0, 2]));
}

#[test]
fn data_flow_reaches_the_wrong_search_result() {
    let cs = cases();
    let eiffel = cs.iter().find(|c| c.task_id == "task_eiffel").unwrap();
    let (_, rep) = predict(eiffel, 1, None, None, RenderConfig::default()).unwrap();
    assert_eq!(rep.path.target, "s0004");
    assert!(rep.path.steps.contains(&"s0002".to_string()), "{:?}", rep.path.steps);
}

#[test]
fn offline_rules_find_the_failed_tool_call() {
    let cs = cases();
    let fib = cs.iter().find(|c| c.task_id == "task_fib").unwrap();
    let (p, _) = predict(fib, 1, None, None, RenderConfig::default()).unwrap();
    assert_eq!(p.predicted_agent, "Coder");
    assert_eq!(p.predicted_steps[0], 2);
}

#[test]
fn judge_pipeline_maps_back_to_benchmark_steps() {
    // Stands in for a model: names the first rendered step that states 1887,
    // or, on the other task, the step with the failed tool.
    let judge = ScriptedJudge(|req| {
        let lines: Vec<&str> = req.user.lines().filter(|l| l.starts_with("{\"step\"")).collect();
        let hit = lines.iter().find(|l| l.contains("1887") || l.contains("Traceback")).unwrap();
        let v: serde_json::Value = serde_json::from_str(hit).unwrap();
        json!({"agent_name": v["agent"], "step_number": v["step"], "reason": "first wrong fact"})
    });
    let cs = cases();
    let preds: Vec<_> = cs
        .iter()
        .map(|c| {
            predict(c, 1, Some((&judge, JudgeMode::AllAtOnce)), None, RenderConfig::default()).unwrap().0
        })
        .collect();
    let r = score(&preds);
    assert_eq!(r.overall.n, 2);
    assert_eq!(r.overall.agent, 1.0, "{preds:?}");
    assert_eq!(r.overall.step, 1.0, "{preds:?}");
    assert_eq!(r.per_system.len(), 2);
    let line = traceelephant_line(&preds[0]);
    assert!(line.contains("\"predicted_step\":\"2\""), "{line}");
}
