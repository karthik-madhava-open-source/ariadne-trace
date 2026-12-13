//! Builds the forward flow graph for a source tree and a set of runs, and
//! reports match precision and recall when labels are given.
//!
//!     ariadne-trace-forward --src adapters/langgraph --scip index.scip \
//!         --run export.pb [--run run.json ...] [--labels labels.json] [--tiers]
//!
//! `--run` takes an OTLP export (`.pb` protobuf or OTLP JSON) or a run graph
//! as returned by the collector's `GET /v1/runs/{id}`. `--tiers` also scores
//! each matching tier on its own. Prints JSON to stdout and a summary to stderr.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::process::ExitCode;

use ariadne_trace_forward::metrics::{evaluate, Labels, MatchMetrics};
use ariadne_trace_forward::{build_forward_graph, is_construct, MatchConfig};
use ariadne_trace_ingest::{build_run_graph, decode, flatten, ContentType};
use ariadne_trace_model::{Coverage, RunGraph};
use ariadne_trace_static::{analyze_dir, ScipIndex};

const USAGE: &str =
    "usage: ariadne-trace-forward --src <dir> [--scip index.scip] --run <file>... [--labels labels.json] [--tiers]";

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("ariadne-trace-forward: {e}\n{USAGE}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), String> {
    let mut args = std::env::args().skip(1);
    let (mut src, mut scip, mut labels, mut runs, mut tiers) = (None, None, None, Vec::new(), false);
    while let Some(a) = args.next() {
        let mut val = || args.next().ok_or(format!("{a} needs a value"));
        match a.as_str() {
            "--src" => src = Some(PathBuf::from(val()?)),
            "--scip" => scip = Some(PathBuf::from(val()?)),
            "--labels" => labels = Some(PathBuf::from(val()?)),
            "--run" => runs.push(PathBuf::from(val()?)),
            "--tiers" => tiers = true,
            other => return Err(format!("unknown argument {other}")),
        }
    }
    let src = src.ok_or("--src is required")?;
    let read = |p: &PathBuf| std::fs::read(p).map_err(|e| format!("{}: {e}", p.display()));

    let index = scip
        .as_ref()
        .map(|p| read(p).and_then(|b| ScipIndex::from_bytes(&b).map_err(|e| e.to_string())))
        .transpose()?;
    let sg = analyze_dir(&src, index.as_ref()).map_err(|e| e.to_string())?;

    let mut graphs: Vec<RunGraph> = Vec::new();
    for p in &runs {
        let bytes = read(p)?;
        if let Ok(g) = serde_json::from_slice::<RunGraph>(&bytes) {
            graphs.push(g);
            continue;
        }
        let ct = if p.extension().is_some_and(|e| e == "json") {
            ContentType::Json
        } else {
            ContentType::Protobuf
        };
        let spans = flatten(&decode(&bytes, ct).map_err(|e| format!("{}: {e}", p.display()))?);
        let traces: BTreeSet<_> = spans.iter().map(|s| s.trace_id.clone()).collect();
        graphs.extend(traces.iter().map(|t| build_run_graph(t, &spans)));
    }

    let fg = build_forward_graph(&sg, &graphs, MatchConfig::ALL);
    let labels: Option<Labels> = labels
        .map(|p| {
            read(&p).and_then(|b| serde_json::from_slice(&b).map_err(|e| format!("{}: {e}", p.display())))
        })
        .transpose()?;

    let mut metrics: BTreeMap<&str, MatchMetrics> = BTreeMap::new();
    if let Some(l) = &labels {
        let mut configs = vec![("all", MatchConfig::ALL)];
        if tiers {
            configs.extend([
                ("no_registered_name", MatchConfig::NO_REGISTERED_NAME),
                ("code_location_only", MatchConfig::CODE_LOCATION_ONLY),
                ("signature_only", MatchConfig::SIGNATURE_ONLY),
            ]);
        }
        for (name, cfg) in configs {
            let matches = if cfg == MatchConfig::ALL {
                fg.matches.clone()
            } else {
                build_forward_graph(&sg, &graphs, cfg).matches
            };
            metrics.insert(name, evaluate(&graphs, &matches, l));
        }
    }

    // Summary.
    let constructs: Vec<_> = fg.nodes.iter().filter(|n| n.static_kind.is_some_and(is_construct)).collect();
    let unhit: Vec<_> =
        constructs.iter().filter(|n| n.coverage == Coverage::Unhit).map(|n| n.id.as_str()).collect();
    let runtime_only = fg.nodes.iter().filter(|n| n.coverage == Coverage::RuntimeOnly).count();
    eprintln!(
        "{} runs, {} steps; static: {} constructs ({} never hit), {} edges{}; runtime-only nodes: {runtime_only}",
        graphs.len(),
        fg.matches.len(),
        constructs.len(),
        unhit.len(),
        sg.edges.len(),
        if sg.scip { ", SCIP-resolved" } else { "" },
    );
    if !unhit.is_empty() {
        eprintln!("never hit: {}", unhit.join(", "));
    }
    eprintln!("match methods: {:?}", fg.methods);
    for (name, m) in &metrics {
        eprintln!(
            "{name:>20}: precision {:.3}, recall {:.3} ({} labelled steps)",
            m.precision, m.recall, m.labelled
        );
    }

    let out = serde_json::json!({ "static": sg, "forward": fg, "metrics": metrics });
    println!("{}", serde_json::to_string_pretty(&out).map_err(|e| e.to_string())?);
    Ok(())
}
