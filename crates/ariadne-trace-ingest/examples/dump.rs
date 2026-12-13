//! Prints the run graph of every trace in an OTLP export file as JSON.
//!
//!     cargo run -p ariadne-trace-ingest --example dump -- path/to/export.pb

use std::collections::BTreeSet;

use ariadne_trace_ingest::{build_run_graph, decode, flatten, ContentType};

fn main() {
    let path = std::env::args().nth(1).expect("usage: dump <file.pb|file.json>");
    let bytes = std::fs::read(&path).expect("read file");
    let ct = if path.ends_with(".json") { ContentType::Json } else { ContentType::Protobuf };
    let spans = flatten(&decode(&bytes, ct).expect("decode"));
    let traces: BTreeSet<_> = spans.iter().map(|s| s.trace_id.clone()).collect();
    for t in traces {
        let g = build_run_graph(&t, &spans);
        println!("{}", serde_json::to_string_pretty(&g).unwrap());
    }
}
