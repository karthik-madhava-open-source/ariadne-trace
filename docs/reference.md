# Reference

Command-line tools, HTTP routes, environment variables and span attributes, as they are on `main`. For a walkthrough, see [getting started](getting-started.md).

## Contents

- [Environment variables](#environment-variables)
- [Collector HTTP API](#collector-http-api)
- [Command-line tools](#command-line-tools)
- [Python adapter API](#python-adapter-api)
- [Span attributes Ariadne reads](#span-attributes-ariadne-reads)

## Environment variables

| Variable | Read by | Default | Meaning |
| --- | --- | --- | --- |
| `ARIADNE_COLLECTOR_ADDR` | `ariadne-trace-collector` | `127.0.0.1:4318` | Address and port the collector listens on. Use `0.0.0.0:4318` to accept connections from other hosts or containers. |
| `RUST_LOG` | `ariadne-trace-collector` | `info` | Log filter, in [`tracing-subscriber` `EnvFilter`](https://docs.rs/tracing-subscriber/latest/tracing_subscriber/filter/struct.EnvFilter.html) syntax, for example `debug` or `ariadne_trace_collector=debug`. |
| `ARIADNE_COLLECTOR_ENDPOINT` | `ariadne_trace_langgraph.instrument()` | `http://127.0.0.1:4318/v1/traces` | Full URL spans are exported to, including `/v1/traces`. An `endpoint=` argument to `instrument()` wins over it. |
| `ARIADNE_AGENT_VERSION` | `ariadne_trace_langgraph.instrument()` | unset | Agent version recorded on every span as the `ariadne.agent.version` resource attribute (use the agent's git SHA). An `agent_version=` argument wins over it. |
| `OTEL_RESOURCE_ATTRIBUTES` | OpenTelemetry SDK, through `instrument()` | unset | Standard OTel variable. Use it to set `ariadne.task.id` and `ariadne.run.outcome` (see [span attributes](#span-attributes-ariadne-reads)). |
| `ARIADNE_E2E_PORT` | `scripts/e2e.sh` | `4399` | Port of the collector the end-to-end script starts. |
| `SCIP_PYTHON_VERSION` | `scripts/scip-index.sh` | `0.6.8` | Version of `@sourcegraph/scip-python` run through `npx`. |
| `TMPDIR` | `scripts/e2e.sh` | `/tmp` | Where the end-to-end script writes its run graph, SCIP index and forward graph. |

`instrument()` passes the endpoint to the exporter explicitly, so the standard `OTEL_EXPORTER_OTLP_ENDPOINT` and `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT` variables have no effect on it. Use `ARIADNE_COLLECTOR_ENDPOINT`.

## Collector HTTP API

`ariadne-trace-collector` serves plain HTTP with no authentication. Runs are kept in memory and lost when it stops.

| Route | Request | Response |
| --- | --- | --- |
| `GET /healthz` | | `200 ok` |
| `POST /v1/traces` | An OTLP/HTTP trace export (`ExportTraceServiceRequest`). `content-type: application/x-protobuf` or `application/json`; `content-encoding: gzip` is accepted. At most 32 MiB after decompression. | `200` with an `ExportTraceServiceResponse` in the request's encoding. `415` for another content type, `413` if too large, `400` if it does not decode. |
| `GET /v1/runs` | | JSON array of run summaries, newest first: `id` (the trace id), `service`, `span_count`, `start_unix_nano`, `end_unix_nano`. |
| `GET /v1/runs/{id}` | | The run graph as JSON: `run`, `steps`, `agents`, `tools`, `edges`. `404` for an unknown id. |

A run graph is rebuilt from all spans received for its trace each time it is requested, so spans that arrive late are included.

**Run graph fields.** `run` has `id`, `service`, `agent_version`, `task_id`, `input`, `final_output`, `outcome` (`pass`, `fail` or `unknown`) and start and end times. Each step has `id`, `run_id`, `kind`, `name`, `schema` (which convention its span followed), `input`, `output`, times, `error`, an optional `code` location (`file`, `function`, `line`), the span's remaining `attributes`, and kind-specific fields such as `tool_call_id` on tools. Step kinds: `llm`, `tool`, `agent`, `workflow`, `node`, `handoff`, `retrieval`, `memory`, `guardrail`, `plan`, and more as conventions add them (see `StepKind` in `crates/ariadne-trace-model/src/lib.rs`). Runtime edges are `PARENT_OF` (span tree, restricted to steps) and `FOLLOWS` (time order). The [design spec](design-spec.md#graph-data-model) describes the full model.

## Command-line tools

All tools print JSON to stdout and diagnostics to stderr, and exit non-zero on error. Run them with `cargo run -p <crate> -- <args>` or from `target/debug/` after `cargo build`.

### `ariadne-trace-collector`

No arguments. Configure it with `ARIADNE_COLLECTOR_ADDR` and `RUST_LOG`.

### `ariadne-trace-forward`

```
ariadne-trace-forward --src <dir> [--scip index.scip] --run <file>... [--labels labels.json] [--tiers]
```

| Flag | Meaning |
| --- | --- |
| `--src <dir>` | Required. Root of the agent's Python source. Code locations on steps must be relative to this directory. |
| `--scip <file>` | A scip-python index of the same source (from `scripts/scip-index.sh`). Makes call resolution exact. |
| `--run <file>` | Repeatable. A run graph from `GET /v1/runs/{id}`, or an OTLP export (`.json` for OTLP JSON, anything else is read as protobuf). Each trace in an export becomes a run. |
| `--labels <file>` | Hand labels of the expected static node per step; adds `metrics` (precision and recall) to the output. Format: `adapters/langgraph/reference_agent/match_labels.json`. |
| `--tiers` | With `--labels`, also score each matching tier on its own (`no_registered_name`, `code_location_only`, `signature_only`). |

Output: `{"static": ..., "forward": {"nodes", "edges", "matches", "methods", "runs"}, "metrics": ...}`. See [forward flow graph](forward-graph.md) for node ids, coverage and matching tiers.

### `ariadne-trace-static`

```
ariadne-trace-static <source root> [--scip index.scip]
```

Prints the static code map: `root`, `nodes`, `edges`, and `scip` (whether an index was used).

### `dump` example (`ariadne-trace-ingest`)

```
cargo run -p ariadne-trace-ingest --example dump -- <export.pb|export.json>
```

Prints the run graph of every trace in an OTLP export file, without a collector.

### Scripts

| Script | What it does |
| --- | --- |
| `scripts/e2e.sh` | Builds and starts the collector, runs the reference agent against it, checks the run graph, then builds the forward graph and checks precision and recall. See [development](development.md#end-to-end-test). |
| `scripts/e2e-adk.sh` | The same for Google ADK: the reference agent in both span sources, then the ADK 2 workflow app (Workflow, MCP toolset, A2A agent). See [google-adk.md](google-adk.md). |
| `scripts/scip-index.sh <src> [out.scip]` | Runs scip-python over a Python source tree (inside its `uv` environment when it has a `pyproject.toml`) and prints the output path. Needs Node.js. Default output `<src>/index.scip`. |

## Python adapter API

Package `ariadne-trace-langgraph`, module `ariadne_trace_langgraph` (source in `adapters/langgraph/src`).

| Name | Signature | What it does |
| --- | --- | --- |
| `instrument` | `instrument(service_name, endpoint=None, agent_version=None, exporter=None, batch=True) -> TracerProvider` | Installs the OpenInference LangChain instrumentor with a new tracer provider and an OTLP/HTTP exporter (or the given `exporter`). Sets resource attributes `service.name`, `ariadne.framework=langgraph` and, if known, `ariadne.agent.version`. Calling it again replaces the previous instrumentation. Call `shutdown()` on the result before exit. |
| `uninstrument` | `uninstrument() -> None` | Removes the instrumentation. |
| `code_location` | decorator | Stamps the current span with the function's `code.file.path` (relative to the working directory), `code.function.name` and `code.line.number` each time it runs. For node functions and tool functions (under `@tool`), sync or async. |
| `DEFAULT_ENDPOINT` | `"http://127.0.0.1:4318/v1/traces"` | |

### Google ADK

Package `ariadne-trace-adk`, module `ariadne_trace_adk` (source in `adapters/adk/src`; guide in [google-adk.md](google-adk.md)).

| Name | Signature | What it does |
| --- | --- | --- |
| `instrument` | `instrument(service_name, endpoint=None, agent_version=None, exporter=None, batch=True, mode="openinference", capture_content=True, a2a=True) -> TracerProvider` | As above, with `ariadne.framework=google-adk`. `mode="openinference"` installs the OpenInference Google ADK instrumentor; `mode="native"` exports ADK's own GenAI spans, turns on their content capture (`capture_content`) and installs the provider globally. `a2a=True` also calls `instrument_a2a()`. The A2A SDK's internal spans are not exported. |
| `uninstrument` | `uninstrument() -> None` | Removes the instrumentation, including the A2A patches. |
| `code_location` | decorator | As above, for ADK function tools and workflow function nodes. Optional: ADK steps also match by registered name. |
| `instrument_a2a` | `instrument_a2a() -> bool` | Carries the trace across ADK A2A calls in this process: every `RemoteA2aAgent` sends `traceparent`, and ADK's A2A executor (behind `to_a2a`) continues it. Run it in caller and server. Idempotent; returns `False` if `google-adk[a2a]` is not installed. |
| `uninstrument_a2a` | `uninstrument_a2a() -> None` | Undoes `instrument_a2a()`. |
| `traced_httpx_client` | `traced_httpx_client(**httpx_kwargs) -> httpx.AsyncClient` | An `httpx.AsyncClient` that sends the W3C `traceparent` header, for A2A clients that are not ADK's. |
| `trace_context_middleware` | `trace_context_middleware(asgi_app) -> asgi_app` | ASGI wrapper that continues the caller's trace from `traceparent`, for A2A servers that are not ADK's. |

## Span attributes Ariadne reads

Besides the OTel GenAI (`gen_ai.*`) and OpenInference (`openinference.span.kind`, `llm.*`, `tool.*`, `input.value`, `output.value`, ...) conventions, ingest reads:

| Attribute | Where | Meaning |
| --- | --- | --- |
| `service.name`, `service.version` | resource | The run's `service`; `service.version` is the fallback for the agent version |
| `ariadne.agent.version` | resource | The run's `agent_version` |
| `ariadne.framework` | resource | The agent framework (`langgraph` or `google-adk` from the adapters) |
| `ariadne.task.id` | root span or resource | The run's `task_id` |
| `ariadne.run.outcome` | root span or resource | `pass` or `fail`; anything else is `unknown` |
| `code.file.path`, `code.function.name`, `code.line.number` | step span | The step's `code` location, used by the forward graph's code-location matching |

The attribute keys are defined in `crates/ariadne-trace-ingest/src/lib.rs` (`keys`).
