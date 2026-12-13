//! Spectrum-based fault localisation across runs of the same task.
//!
//! Steps are matched across runs by a canonical signature: agent, the turn
//! they ran in (nearest agent or graph-node step, with its ordinal), step
//! kind, tool or step name, and occurrence index within that turn. A signature seen more often in
//! failing runs than in passing runs scores higher (Ochiai by default).
//!
//! Plain coverage cannot tell runs apart when every run takes the same path
//! (a deterministic graph with a bad tool result). [`SpectrumKey::Output`]
//! also keys each step by a hash of its output content (ids and metadata
//! stripped), so "this tool returned *this* in every failing run" scores.

use std::collections::{BTreeMap, HashMap, HashSet};

use ariadne_trace_model::{EdgeKind, Outcome, RunGraph, StepKind};
use ariadne_trace_reverse::text::Payload;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpectrumKey {
    /// Which steps ran.
    Coverage,
    /// Which steps ran and what they output.
    Output,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Formula {
    Ochiai,
    Tarantula,
    /// D* with star = 2.
    DStar,
}

/// Canonical signature of every step in a run:
/// `agent|turn|kind|name#k`, where `turn` is the nearest agent or graph-node
/// step as `name#n` (its n-th run in this run, from 0) and `k` counts steps
/// of the same kind and name within that turn.
pub fn signatures(run: &RunGraph) -> HashMap<String, String> {
    let parent: HashMap<&str, &str> =
        run.edges_of(EdgeKind::ParentOf).map(|e| (e.to.as_str(), e.from.as_str())).collect();
    // Ordinal of each turn step among turns with the same name.
    let mut turn_ordinal: HashMap<&str, String> = HashMap::new();
    let mut per_name: HashMap<&str, usize> = HashMap::new();
    for s in run.steps.iter().filter(|s| matches!(s.kind, StepKind::Agent | StepKind::Node)) {
        let n = per_name.entry(s.name.as_str()).or_default();
        turn_ordinal.insert(s.id.as_str(), format!("{}#{}", s.name, n));
        *n += 1;
    }
    let mut seen: HashMap<(String, String), usize> = HashMap::new();
    let mut out = HashMap::new();
    for s in &run.steps {
        let mut turn = "-".to_string();
        let mut cur = parent.get(s.id.as_str()).copied();
        while let Some(p) = cur {
            if let Some(t) = turn_ordinal.get(p) {
                turn = t.clone();
                break;
            }
            cur = parent.get(p).copied();
        }
        let kind = serde_json::to_value(s.kind)
            .ok()
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_default();
        let name = s.tool_name.clone().unwrap_or_else(|| s.name.clone());
        let local = format!("{kind}|{name}");
        let k = seen.entry((turn.clone(), local.clone())).or_default();
        let sig = format!("{}|{}|{}#{}", s.agent.as_deref().unwrap_or("-"), turn, local, k);
        *k += 1;
        out.insert(s.id.clone(), sig);
    }
    out
}

fn content_hash(raw: Option<&str>) -> String {
    let p = Payload::parse(raw, 1);
    let mut h = Sha256::new();
    for u in &p.units {
        h.update(u.as_bytes());
        h.update([0]);
    }
    h.finalize()[..6].iter().map(|b| format!("{b:02x}")).collect()
}

/// Spectrum keys for each step of a run.
pub fn keys(run: &RunGraph, key: SpectrumKey) -> HashMap<String, String> {
    let sig = signatures(run);
    run.steps
        .iter()
        .map(|s| {
            let base = sig[&s.id].clone();
            let k = match key {
                SpectrumKey::Coverage => base,
                SpectrumKey::Output => format!("{base}@{}", content_hash(s.output.as_deref())),
            };
            (s.id.clone(), k)
        })
        .collect()
}

/// Pass/fail counts per key over a set of runs of one task.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Spectrum {
    pub key: SpectrumKey,
    pub formula: Formula,
    pub total_fail: usize,
    pub total_pass: usize,
    /// key -> (failing runs containing it, passing runs containing it)
    pub counts: BTreeMap<String, (usize, usize)>,
}

impl Spectrum {
    /// Builds from runs with a known outcome; runs with `Outcome::Unknown` are skipped.
    pub fn build(runs: &[RunGraph], key: SpectrumKey, formula: Formula) -> Self {
        let mut counts: BTreeMap<String, (usize, usize)> = BTreeMap::new();
        let (mut tf, mut tp) = (0, 0);
        for r in runs {
            let failed = match r.run.outcome {
                Outcome::Fail => true,
                Outcome::Pass => false,
                Outcome::Unknown => continue,
            };
            if failed {
                tf += 1
            } else {
                tp += 1
            }
            let ks: HashSet<String> = keys(r, key).into_values().collect();
            for k in ks {
                let c = counts.entry(k).or_default();
                if failed {
                    c.0 += 1
                } else {
                    c.1 += 1
                }
            }
        }
        Self { key, formula, total_fail: tf, total_pass: tp, counts }
    }

    /// Whether the spectrum can say anything: it needs failing and passing runs.
    pub fn usable(&self) -> bool {
        self.total_fail > 0 && self.total_pass > 0
    }

    /// Suspiciousness of a key in [0, 1], rescaled so that a step present in
    /// every run, passing and failing alike (which says nothing), scores 0.
    pub fn score(&self, key: &str) -> f64 {
        let (ef, ep) = self.counts.get(key).copied().unwrap_or((0, 0));
        let raw = self.raw(ef, ep);
        let base = self.raw(self.total_fail, self.total_pass);
        if base >= 1.0 {
            return raw;
        }
        ((raw - base) / (1.0 - base)).max(0.0)
    }

    /// The formula's own value.
    pub fn raw(&self, ef: usize, ep: usize) -> f64 {
        let (ef, ep, tf, tp) = (ef as f64, ep as f64, self.total_fail as f64, self.total_pass as f64);
        if ef == 0.0 || tf == 0.0 {
            return 0.0;
        }
        match self.formula {
            Formula::Ochiai => ef / (tf * (ef + ep)).sqrt(),
            Formula::Tarantula => {
                let f = ef / tf;
                let p = if tp > 0.0 { ep / tp } else { 0.0 };
                f / (f + p)
            }
            Formula::DStar => {
                let nf = tf - ef;
                let raw = if ep + nf == 0.0 { f64::INFINITY } else { ef * ef / (ep + nf) };
                // Squash to [0, 1]: equal to 1 when every failing run has it and no passing run does.
                if raw.is_infinite() {
                    1.0
                } else {
                    raw / (raw + 1.0)
                }
            }
        }
    }

    /// Suspiciousness of each step of `run`.
    pub fn scores_for(&self, run: &RunGraph) -> HashMap<String, f64> {
        keys(run, self.key).into_iter().map(|(id, k)| (id, self.score(&k))).collect()
    }
}
