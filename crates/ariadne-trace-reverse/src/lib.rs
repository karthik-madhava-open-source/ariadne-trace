//! Reverse trace: from one output back to every step that influenced it.
//!
//! - [`dataflow`] infers `FEEDS` edges (data flow) between the steps of a run:
//!   explicit ids first, then text overlap, embeddings last and flagged.
//! - [`path`] walks those edges backwards from an output to its causal path
//!   and prunes steps that fed nothing into it.
//! - [`scores`] runs pluggable step evaluators over the path and rolls scores
//!   up to agent and run level.
//! - [`metrics`] measures inferred edges against hand labels.

pub mod dataflow;
pub mod metrics;
pub mod path;
pub mod scores;
pub mod text;

pub use dataflow::{infer_feeds, DataflowConfig, Embedder, RunIndex};
pub use path::{causal_path, CausalPath, PathConfig};
pub use scores::{default_evaluators, rollup, score_steps, EvalContext, StepEvaluator};
