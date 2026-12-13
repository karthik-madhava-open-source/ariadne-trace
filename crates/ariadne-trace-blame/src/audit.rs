//! LLM handoff audit, in the style of BLADE (arXiv 2610.18780).
//!
//! ID and text-overlap matching ([`ariadne_trace_reverse::dataflow`]) find
//! data flow that is visible in the bytes: a tool-call id, a copied string.
//! They miss handoffs where the content was paraphrased, summarised or only
//! acted on. They also cannot tell whether a handoff was used *well*. The
//! audit asks a judge, for each audited step, which earlier steps it actually
//! relied on (from the matched sources plus a window of recent steps), and how
//! it used each one:
//!
//! | label | group | meaning |
//! |---|---|---|
//! | `faithful` | kept | used correctly |
//! | `dropped` | breach | ignored a requirement or fact it needed |
//! | `distorted` | breach | misread, miscopied or changed it |
//! | `unsupported` | breach | claimed something the source does not support |
//! | `inherited_error` | inherited | passed on an error the source already had |
//! | `repaired` | repaired | noticed and fixed an error in the source |
//!
//! Two things come out. Handoffs the matchers missed become `FEEDS` edges with
//! [`MatchMethod::Audit`], so the causal path can follow them. And the labels
//! become the `audit` blame signal: a breach points at the consumer, while an
//! inherited or repaired error points at the source.
//!
//! The differences from BLADE: candidates start from the matched edges instead
//! of every earlier event; several consumers are audited per call to bound
//! cost; and the result is one signal among several, not the final verdict.

use std::collections::{BTreeMap, HashMap, HashSet};

use ariadne_trace_model::{Edge, EdgeKind, MatchMethod, RunGraph};
use serde::Serialize;
use serde_json::json;

use crate::judge::{Judge, JudgeError, JudgeRequest, JudgeStep, RequestKind, TaskContext, SYSTEM};
use crate::render::{render, RenderConfig};

#[derive(Debug, Clone, Copy)]
pub struct AuditConfig {
    /// Recent earlier steps offered as candidates besides the matched sources.
    pub window: usize,
    /// Sources kept per consumer (BLADE keeps the top 2).
    pub max_sources: usize,
    /// Consumers audited per judge call.
    pub chunk: usize,
    /// Confidence given to edges the audit adds (at or above the path's
    /// default threshold, so the path follows them).
    pub edge_confidence: f64,
    /// How steps are rendered (blame passes its own render settings).
    pub render: RenderConfig,
}

impl Default for AuditConfig {
    fn default() -> Self {
        Self { window: 4, max_sources: 2, chunk: 20, edge_confidence: 0.7, render: RenderConfig::default() }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HandoffUse {
    Faithful,
    Dropped,
    Distorted,
    Unsupported,
    InheritedError,
    Repaired,
}

impl HandoffUse {
    pub const ALL: [&'static str; 6] =
        ["faithful", "dropped", "distorted", "unsupported", "inherited_error", "repaired"];

    fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "faithful" => Self::Faithful,
            "dropped" => Self::Dropped,
            "distorted" => Self::Distorted,
            "unsupported" => Self::Unsupported,
            "inherited_error" => Self::InheritedError,
            "repaired" => Self::Repaired,
            _ => return None,
        })
    }

    pub fn is_breach(self) -> bool {
        matches!(self, Self::Dropped | Self::Distorted | Self::Unsupported)
    }
}

/// One audited handoff.
#[derive(Debug, Clone, Serialize)]
pub struct Handoff {
    pub from: String,
    pub to: String,
    #[serde(rename = "use")]
    pub use_: HandoffUse,
    pub reason: String,
    /// The matchers had already found this edge.
    pub matched: bool,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct AuditReport {
    pub handoffs: Vec<Handoff>,
    /// `FEEDS` edges the matchers missed.
    pub added: Vec<Edge>,
    pub calls: usize,
}

impl AuditReport {
    /// The `audit` blame signal per step, with evidence. A breach scores the
    /// consumer 1.0. An inherited or repaired error scores the source 0.6
    /// (the error was already there) and an inheriting consumer 0.3.
    pub fn signal(&self) -> HashMap<String, (f64, Vec<String>)> {
        let mut out: HashMap<String, (f64, Vec<String>)> = HashMap::new();
        let mut bump = |id: &str, v: f64, why: String| {
            let e = out.entry(id.to_string()).or_insert((0.0, Vec::new()));
            e.0 = e.0.max(v);
            e.1.push(why);
        };
        for h in &self.handoffs {
            let label = serde_json::to_value(h.use_).unwrap();
            let label = label.as_str().unwrap_or_default();
            match h.use_ {
                u if u.is_breach() => {
                    bump(&h.to, 1.0, format!("audit: {label} input from {}: {}", h.from, h.reason))
                }
                HandoffUse::InheritedError => {
                    bump(&h.to, 0.3, format!("audit: inherited an error from {}: {}", h.from, h.reason));
                    bump(&h.from, 0.6, format!("audit: its error was passed on by {}: {}", h.to, h.reason));
                }
                HandoffUse::Repaired => {
                    bump(&h.from, 0.6, format!("audit: its error was repaired by {}: {}", h.to, h.reason))
                }
                _ => {}
            }
        }
        out
    }
}

/// Audits the handoffs into each of `consumers`. `order` is every step the
/// judge may see, in start order (non-container steps); `feeds` are the
/// matched edges.
pub fn audit(
    judge: &dyn Judge,
    task: &TaskContext,
    run: &RunGraph,
    order: &[String],
    consumers: &[String],
    feeds: &[Edge],
    cfg: AuditConfig,
) -> Result<AuditReport, JudgeError> {
    let rendered = render(run, order, cfg.render);
    let idx: HashMap<&str, usize> = order.iter().enumerate().map(|(i, s)| (s.as_str(), i)).collect();
    let matched: HashSet<(&str, &str)> = feeds
        .iter()
        .filter(|e| e.kind == EdgeKind::Feeds)
        .map(|e| (e.from.as_str(), e.to.as_str()))
        .collect();

    // Candidates per consumer (0-based indexes into `order`).
    let mut jobs: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for c in consumers {
        let Some(&k) = idx.get(c.as_str()) else { continue };
        let mut cand: Vec<usize> = feeds
            .iter()
            .filter(|e| e.kind == EdgeKind::Feeds && e.to == *c)
            .filter_map(|e| idx.get(e.from.as_str()).copied())
            .filter(|&i| i < k)
            .collect();
        cand.extend(k.saturating_sub(cfg.window)..k);
        cand.sort_unstable();
        cand.dedup();
        if !cand.is_empty() {
            jobs.insert(k, cand);
        }
    }

    let mut rep = AuditReport::default();
    let mut seen_edges: HashSet<(String, String)> = HashSet::new();
    let jobs: Vec<(usize, Vec<usize>)> = jobs.into_iter().collect();
    for chunk in jobs.chunks(cfg.chunk.max(1)) {
        let last = chunk.last().map(|(k, _)| *k).unwrap_or(0);
        let req = audit_request(task, &rendered[..=last], chunk);
        let v = judge.ask(&req)?;
        rep.calls += 1;
        let allowed: HashMap<usize, &Vec<usize>> = chunk.iter().map(|(k, c)| (*k, c)).collect();
        let mut kept: HashMap<usize, usize> = HashMap::new();
        for h in v["handoffs"].as_array().into_iter().flatten() {
            // Step numbers in the prompt are 1-based.
            let (Some(to), Some(from)) = (h["step"].as_u64(), h["from"].as_u64()) else { continue };
            let (to, from) = (to as usize, from as usize);
            if to == 0 || from == 0 {
                continue;
            }
            let (to, from) = (to - 1, from - 1);
            let Some(cands) = allowed.get(&to) else { continue };
            if !cands.contains(&from) {
                continue;
            }
            let Some(use_) = h["use"].as_str().and_then(HandoffUse::parse) else { continue };
            let n = kept.entry(to).or_default();
            if *n >= cfg.max_sources {
                continue;
            }
            *n += 1;
            let (f, t) = (order[from].clone(), order[to].clone());
            let is_matched = matched.contains(&(f.as_str(), t.as_str()));
            if !is_matched && seen_edges.insert((f.clone(), t.clone())) {
                rep.added.push(Edge {
                    kind: EdgeKind::Feeds,
                    from: f.clone(),
                    to: t.clone(),
                    method: Some(MatchMethod::Audit),
                    confidence: Some(cfg.edge_confidence),
                });
            }
            rep.handoffs.push(Handoff {
                from: f,
                to: t,
                use_,
                reason: h["reason"].as_str().unwrap_or_default().to_string(),
                matched: is_matched,
            });
        }
    }
    Ok(rep)
}

fn audit_request(task: &TaskContext, steps: &[JudgeStep], jobs: &[(usize, Vec<usize>)]) -> JudgeRequest {
    let audit_lines: Vec<String> = jobs
        .iter()
        .map(|(k, c)| {
            json!({"step": k + 1, "candidate_sources": c.iter().map(|i| i + 1).collect::<Vec<_>>()})
                .to_string()
        })
        .collect();
    let user = format!(
        "<task_context>\n{}\n</task_context>\n<trace>\n{}\n</trace>\n<audit>\n{}\n</audit>\n\n\
The run failed. For each step listed in <audit>, decide which of its candidate source steps it actually \
relied on (at most two, the most important first; none if it relied on none of them), and how it used \
each one:\n\
- faithful: used the source correctly\n\
- dropped: ignored a requirement, constraint or fact from the source that it needed\n\
- distorted: misread, miscopied or changed what the source said\n\
- unsupported: claimed something the source does not support\n\
- inherited_error: passed on an error that was already in the source\n\
- repaired: noticed and fixed an error in the source\n\
Judge only how the step used its sources, not whether the sources themselves were right.\n\
Reply with a JSON object: {{\"handoffs\": [{{\"step\": the audited step, \"from\": a candidate source, \
\"use\": one of the labels above, \"reason\": one sentence}}]}}.",
        serde_json::to_string_pretty(task).unwrap(),
        steps.iter().map(|s| serde_json::to_string(s).unwrap()).collect::<Vec<_>>().join("\n"),
        audit_lines.join("\n"),
    );
    JudgeRequest {
        kind: RequestKind::HandoffAudit,
        system: SYSTEM.into(),
        user,
        schema: json!({
            "type": "object",
            "properties": {
                "handoffs": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "step": {"type": "integer"},
                            "from": {"type": "integer"},
                            "use": {"type": "string", "enum": HandoffUse::ALL},
                            "reason": {"type": "string"}
                        },
                        "required": ["step", "from", "use", "reason"],
                        "additionalProperties": false
                    }
                }
            },
            "required": ["handoffs"],
            "additionalProperties": false
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::judge::ScriptedJudge;
    use ariadne_trace_model::{Outcome, Run, SourceSchema, Step, StepKind};

    fn run3() -> RunGraph {
        let mk = |id: &str, agent: &str, out: &str, t: u64| Step {
            id: id.into(),
            run_id: "run".into(),
            kind: StepKind::Llm,
            name: id.into(),
            schema: SourceSchema::OpenInference,
            agent: Some(agent.into()),
            model: None,
            tool_name: None,
            tool_call_id: None,
            input: Some(format!("in {id}")),
            output: Some(out.into()),
            tokens: Default::default(),
            cost_usd: None,
            start_unix_nano: t,
            end_unix_nano: t + 1,
            error: false,
            code: None,
            attributes: Default::default(),
        };
        RunGraph {
            run: Run {
                id: "run".into(),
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
                mk("a", "planner", "Find the 2019 figure.", 1),
                mk("b", "searcher", "The 2021 figure is 7.", 3),
                mk("c", "writer", "Answer: 7", 5),
            ],
            agents: vec![],
            tools: vec![],
            edges: vec![],
        }
    }

    #[test]
    fn audit_adds_missed_edges_and_labels_breaches() {
        let run = run3();
        let order: Vec<String> = vec!["a".into(), "b".into(), "c".into()];
        let feeds = vec![Edge {
            kind: EdgeKind::Feeds,
            from: "b".into(),
            to: "c".into(),
            method: Some(MatchMethod::TextOverlap),
            confidence: Some(0.9),
        }];
        let judge = ScriptedJudge(|req: &JudgeRequest| {
            assert_eq!(req.kind, RequestKind::HandoffAudit);
            assert!(req.user.contains("{\"candidate_sources\":[1],\"step\":2}"));
            json!({"handoffs": [
                {"step": 2, "from": 1, "use": "dropped", "reason": "searched 2021, not 2019"},
                {"step": 3, "from": 2, "use": "inherited_error", "reason": "copied the wrong year"},
                {"step": 3, "from": 3, "use": "faithful", "reason": "not a candidate: ignored"},
                {"step": 3, "from": 1, "use": "bogus", "reason": "bad label: ignored"}
            ]})
        });
        let rep = audit(
            &judge,
            &TaskContext::default(),
            &run,
            &order,
            &["b".into(), "c".into()],
            &feeds,
            AuditConfig::default(),
        )
        .unwrap();
        assert_eq!(rep.calls, 1);
        assert_eq!(rep.handoffs.len(), 2);
        // a -> b was not matched, so it is added; b -> c was.
        assert_eq!(rep.added.len(), 1);
        assert_eq!((rep.added[0].from.as_str(), rep.added[0].to.as_str()), ("a", "b"));
        assert_eq!(rep.added[0].method, Some(MatchMethod::Audit));
        assert!(rep.handoffs[1].matched);
        let sig = rep.signal();
        assert_eq!(sig["b"].0, 1.0, "breach scores the consumer; inheritance scores the source 0.6");
        assert_eq!(sig["c"].0, 0.3);
    }

    #[test]
    fn audit_respects_chunk_and_source_cap() {
        let run = run3();
        let order: Vec<String> = vec!["a".into(), "b".into(), "c".into()];
        let calls = std::sync::atomic::AtomicUsize::new(0);
        let judge = ScriptedJudge(|_req: &JudgeRequest| {
            calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            json!({"handoffs": [
                {"step": 3, "from": 1, "use": "faithful", "reason": "-"},
                {"step": 3, "from": 2, "use": "faithful", "reason": "-"}
            ]})
        });
        let cfg = AuditConfig { chunk: 1, max_sources: 1, ..Default::default() };
        let rep = audit(&judge, &TaskContext::default(), &run, &order, &order, &[], cfg).unwrap();
        // Step 1 has no earlier steps, so two consumers, one per call.
        assert_eq!(rep.calls, 2);
        assert_eq!(rep.handoffs.len(), 1, "one source kept for step 3; step 2's call named only step 3");
    }
}
