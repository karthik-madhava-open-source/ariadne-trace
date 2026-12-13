//! Span ingest: decode OTLP trace exports and normalise OTel GenAI and
//! OpenInference spans into the internal graph model.
//!
//! The pipeline has three stages:
//!
//! 1. [`decode`]: OTLP/HTTP body (protobuf or JSON) to an export request.
//! 2. [`flatten`]: export request to flat [`SpanRecord`]s with plain JSON
//!    attribute values, resource attributes folded in.
//! 3. [`build_run_graph`]: all spans of one trace to a [`RunGraph`]: steps,
//!    agents, tools, and PARENT_OF / FOLLOWS edges.
//!
//! Spans that are not agent steps (HTTP client spans, framework-internal chain
//! plumbing) are kept out of the step list but still walked when resolving a
//! step's parent, so the step tree skips over them.

mod attrs;
mod classify;
mod decode;
mod graph;

pub use classify::{classify, Classification};
pub use decode::{decode, flatten, ContentType, DecodeError, SpanRecord};
pub use graph::build_run_graph;

/// Attribute keys this crate reads, in one place so adapters and tests agree.
pub mod keys {
    // OTel GenAI semantic conventions (status: Development).
    pub const GENAI_OPERATION: &str = "gen_ai.operation.name";
    pub const GENAI_AGENT_NAME: &str = "gen_ai.agent.name";
    pub const GENAI_REQUEST_MODEL: &str = "gen_ai.request.model";
    pub const GENAI_RESPONSE_MODEL: &str = "gen_ai.response.model";
    pub const GENAI_TOOL_NAME: &str = "gen_ai.tool.name";
    pub const GENAI_TOOL_DESCRIPTION: &str = "gen_ai.tool.description";
    pub const GENAI_TOOL_CALL_ID: &str = "gen_ai.tool.call.id";
    pub const GENAI_TOOL_CALL_ARGUMENTS: &str = "gen_ai.tool.call.arguments";
    pub const GENAI_TOOL_CALL_RESULT: &str = "gen_ai.tool.call.result";
    pub const GENAI_INPUT_MESSAGES: &str = "gen_ai.input.messages";
    pub const GENAI_OUTPUT_MESSAGES: &str = "gen_ai.output.messages";
    pub const GENAI_USAGE_INPUT: &str = "gen_ai.usage.input_tokens";
    pub const GENAI_USAGE_OUTPUT: &str = "gen_ai.usage.output_tokens";
    pub const GENAI_PROVIDER: &str = "gen_ai.provider.name";
    pub const ERROR_TYPE: &str = "error.type";

    // OpenInference.
    pub const OI_SPAN_KIND: &str = "openinference.span.kind";
    pub const OI_INPUT_VALUE: &str = "input.value";
    pub const OI_OUTPUT_VALUE: &str = "output.value";
    pub const OI_MODEL_NAME: &str = "llm.model_name";
    pub const OI_PROVIDER: &str = "llm.provider";
    pub const OI_TOKENS_PROMPT: &str = "llm.token_count.prompt";
    pub const OI_TOKENS_COMPLETION: &str = "llm.token_count.completion";
    pub const OI_COST_TOTAL: &str = "llm.cost.total";
    pub const OI_TOOL_NAME: &str = "tool.name";
    pub const OI_TOOL_DESCRIPTION: &str = "tool.description";
    pub const OI_TOOL_ID: &str = "tool.id";
    pub const OI_TOOL_CALL_ID: &str = "tool_call.id";
    pub const OI_AGENT_NAME: &str = "agent.name";
    pub const OI_GRAPH_NODE_ID: &str = "graph.node.id";
    pub const OI_GRAPH_NODE_NAME: &str = "graph.node.name";
    pub const OI_METADATA: &str = "metadata";

    // OTel code attributes (current names, then the deprecated ones).
    pub const CODE_FILE: &str = "code.file.path";
    pub const CODE_FUNCTION: &str = "code.function.name";
    pub const CODE_LINE: &str = "code.line.number";
    pub const CODE_FILE_OLD: &str = "code.filepath";
    pub const CODE_FUNCTION_OLD: &str = "code.function";
    pub const CODE_LINE_OLD: &str = "code.lineno";

    // Resource and run attributes set by our adapters.
    pub const SERVICE_NAME: &str = "service.name";
    pub const SERVICE_VERSION: &str = "service.version";
    pub const ARIADNE_AGENT_VERSION: &str = "ariadne.agent.version";
    pub const ARIADNE_FRAMEWORK: &str = "ariadne.framework";
    pub const ARIADNE_TASK_ID: &str = "ariadne.task.id";
    pub const ARIADNE_RUN_OUTCOME: &str = "ariadne.run.outcome";
}
