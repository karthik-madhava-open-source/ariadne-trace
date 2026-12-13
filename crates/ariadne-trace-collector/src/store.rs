//! Span storage behind a trait, so the in-memory store used in step 1 can be
//! swapped for Postgres without touching the HTTP layer.

use std::collections::{BTreeMap, HashMap};
use std::sync::RwLock;

use ariadne_trace_ingest::SpanRecord;

/// Summary of one run, for listing.
#[derive(Debug, Clone, serde::Serialize)]
pub struct RunSummary {
    pub id: String,
    pub service: Option<String>,
    pub span_count: usize,
    pub start_unix_nano: u64,
    pub end_unix_nano: u64,
}

pub trait SpanStore: Send + Sync + 'static {
    /// Adds spans. A span id seen again replaces the earlier copy.
    fn insert(&self, spans: Vec<SpanRecord>);
    /// All spans of one trace, or `None` if the trace is unknown.
    fn trace(&self, trace_id: &str) -> Option<Vec<SpanRecord>>;
    /// Runs, newest first.
    fn runs(&self) -> Vec<RunSummary>;
}

/// Process-local store. Data is lost on restart.
#[derive(Default)]
pub struct MemoryStore {
    traces: RwLock<HashMap<String, BTreeMap<String, SpanRecord>>>,
}

impl SpanStore for MemoryStore {
    fn insert(&self, spans: Vec<SpanRecord>) {
        let mut traces = self.traces.write().expect("store lock poisoned");
        for s in spans {
            traces.entry(s.trace_id.clone()).or_default().insert(s.span_id.clone(), s);
        }
    }

    fn trace(&self, trace_id: &str) -> Option<Vec<SpanRecord>> {
        let traces = self.traces.read().expect("store lock poisoned");
        traces.get(trace_id).map(|m| m.values().cloned().collect())
    }

    fn runs(&self) -> Vec<RunSummary> {
        let traces = self.traces.read().expect("store lock poisoned");
        let mut out: Vec<RunSummary> = traces
            .iter()
            .map(|(id, spans)| RunSummary {
                id: id.clone(),
                service: spans.values().find_map(|s| {
                    s.resource.get("service.name").and_then(|v| v.as_str()).map(str::to_string)
                }),
                span_count: spans.len(),
                start_unix_nano: spans.values().map(|s| s.start_unix_nano).min().unwrap_or(0),
                end_unix_nano: spans.values().map(|s| s.end_unix_nano).max().unwrap_or(0),
            })
            .collect();
        out.sort_by(|a, b| b.start_unix_nano.cmp(&a.start_unix_nano).then_with(|| a.id.cmp(&b.id)));
        out
    }
}
