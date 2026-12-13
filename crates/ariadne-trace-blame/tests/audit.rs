//! The handoff audit inside blame: a paraphrased handoff the text matcher
//! cannot see joins the causal path, and a breach it labels becomes evidence.

use ariadne_trace_blame::audit::AuditConfig;
use ariadne_trace_blame::judge::{JudgeRequest, RequestKind, ScriptedJudge};
use ariadne_trace_blame::{blame, BlameConfig};
use ariadne_trace_model::{Edge, EdgeKind, Outcome, Run, RunGraph, SourceSchema, Step, StepKind};
use serde_json::json;

fn step(id: &str, agent: &str, input: &str, output: &str, t: u64) -> Step {
    Step {
        id: id.into(),
        run_id: "r".into(),
        kind: StepKind::Llm,
        name: "chat".into(),
        schema: SourceSchema::OpenInference,
        agent: Some(agent.into()),
        model: None,
        tool_name: None,
        tool_call_id: None,
        input: Some(input.into()),
        output: Some(output.into()),
        tokens: Default::default(),
        cost_usd: None,
        start_unix_nano: t * 10,
        end_unix_nano: t * 10 + 5,
        error: false,
        code: None,
        attributes: Default::default(),
    }
}

/// The planner asks for the 2019 figure; the researcher, paraphrasing the
/// plan, looks up 2021; the writer reports the researcher's number. Only the
/// researcher -> writer handoff shares text.
fn run() -> RunGraph {
    RunGraph {
        run: Run {
            id: "r".into(),
            service: None,
            agent_version: None,
            task_id: None,
            input: None,
            final_output: None,
            outcome: Outcome::Fail,
            start_unix_nano: 0,
            end_unix_nano: 0,
        },
        steps: vec![
            step(
                "plan",
                "planner",
                "What was ACME revenue in 2019?",
                "Look up ACME's revenue for fiscal year 2019.",
                1,
            ),
            step("chit", "observer", "status?", "All agents are running normally today.", 2),
            step(
                "research",
                "researcher",
                "Find the company's most recent annual sales.",
                "ACME annual revenue for 2021 was 7.4 billion dollars.",
                3,
            ),
            step(
                "write",
                "writer",
                "ACME annual revenue for 2021 was 7.4 billion dollars.",
                "ACME annual revenue for 2021 was 7.4 billion dollars.",
                4,
            ),
        ],
        agents: vec![],
        tools: vec![],
        edges: vec![],
    }
}

#[test]
fn audit_extends_the_path_and_blames_the_breach() {
    let g = run();
    let base = blame(&g, None, &BlameConfig::default()).unwrap();
    assert!(!base.path.steps.contains(&"plan".to_string()), "plan -> research is paraphrased: no text edge");

    // Step numbers in the audit prompt: plan 1, chit 2, research 3, write 4.
    let judge = ScriptedJudge(|req: &JudgeRequest| {
        assert_eq!(req.kind, RequestKind::HandoffAudit);
        json!({"handoffs": [
            {"step": 3, "from": 1, "use": "distorted", "reason": "asked for 2019, searched the latest year"},
            {"step": 4, "from": 3, "use": "inherited_error", "reason": "reported the wrong year's figure"}
        ]})
    });
    let cfg = BlameConfig { audit: Some((&judge, AuditConfig::default())), top_k: 0, ..Default::default() };
    let rep = blame(&g, None, &cfg).unwrap();
    let audit = rep.audit.as_ref().unwrap();
    assert_eq!(audit.calls, 1);
    assert_eq!(
        audit.added,
        vec![Edge {
            kind: EdgeKind::Feeds,
            from: "plan".into(),
            to: "research".into(),
            method: Some(ariadne_trace_model::MatchMethod::Audit),
            confidence: Some(0.7),
        }]
    );
    assert!(rep.path.steps.contains(&"plan".to_string()), "the audited edge joins the path");
    assert!(!rep.path.steps.contains(&"chit".to_string()));
    let top = &rep.verdict.suspects[0];
    assert_eq!(top.step_id, "research");
    assert_eq!(top.signals["audit"], 1.0);
    assert!(top.evidence.iter().any(|e| e.contains("distorted")));
}
