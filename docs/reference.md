# Reference

This document gives the command-line tools, HTTP routes, environment variables and span attributes that are on `main`. For a full procedure, refer to [get started](getting-started.md).

## Contents

- [Environment variables](#environment-variables)
- [Collector HTTP API](#collector-http-api)
- [Command-line tools](#command-line-tools)
- [Python adapter API](#python-adapter-api)
- [Span attributes that Ariadne reads](#span-attributes-that-ariadne-reads)

## Environment variables

| Variable | Read by | Default | Meaning |
| --- | --- | --- | --- |
| `ARIADNE_COLLECTOR_ADDR` | `ariadne-trace-collector` | `127.0.0.1:4318` | Address and port on which the collector listens. To accept connections from other hosts or containers, use `0.0.0.0:4318`. |
| `RUST_LOG` | `ariadne-trace-collector` | `info` | Log filter, in the [`tracing-subscriber` `EnvFilter`](https://docs.rs/tracing-subscriber/latest/tracing_subscriber/filter/struct.EnvFilter.html) syntax. Examples: `debug` or `ariadne_trace_collector=debug`. |
| `ARIADNE_COLLECTOR_ENDPOINT` | `ariadne_trace_langgraph.instrument()` | `http://127.0.0.1:4318/v1/traces` | Full URL to which the exporter sends spans, with `/v1/traces`. An `endpoint=` argument to `instrument()` has priority over it. |
| `ARIADNE_AGENT_VERSION` | `ariadne_trace_langgraph.instrument()` | unset | Agent version. Each span records it as the `ariadne.agent.version` resource attribute. Use the git SHA of the agent. An `agent_version=` argument has priority over it. |
| `OTEL_RESOURCE_ATTRIBUTES` | OpenTelemetry SDK, through `instrument()` | unset | Standard OTel variable. Use it to set `ariadne.task.id` and `ariadne.run.outcome` (refer to [span attributes](#span-attributes-that-ariadne-reads)). |
| `ANTHROPIC_API_KEY` | `ariadne-trace-blame --judge anthropic` | unset | Claude API key for the blame judge. |
| `ARIADNE_JUDGE_MODEL` | `ariadne-trace-blame` | `claude-opus-5-5` (anthropic) | Judge model. You must set it for `openai` and `agentracer`. |
| `ARIADNE_JUDGE_EFFORT` | `ariadne-trace-blame --judge anthropic` | `medium` | Claude effort level for the judge. |
| `ARIADNE_JUDGE_BASE_URL` | `ariadne-trace-blame` | `https://api.anthropic.com` (anthropic) | API base URL. You must set it for `openai` and `agentracer`. Example for vLLM: `http://127.0.0.1:8000/v1`. |
| `ARIADNE_JUDGE_API_KEY` | `ariadne-trace-blame` | unset | Bearer token for an OpenAI-compatible endpoint. With `--judge anthropic`, it is the Claude API key when `ANTHROPIC_API_KEY` is unset. |
| `ARIADNE_JUDGE_FORMAT` | `ariadne-trace-blame --judge openai` | `json` | `json` (JSON that agrees with a schema) or `answer-tag` (the AgenTracer format `<answer>agent \| step</answer>`). |
| `ARIADNE_BENCH_DIR` | `scripts/bench-blame.sh` | `.bench` | Directory for datasets, judge caches and results. |
| `ARIADNE_BENCH_MAX_CALLS` | `scripts/bench-blame.sh` | `2000` | Hard cap on paid judge calls for each run. |
| `ARIADNE_FAULT` | reference agent | unset | Injects a fault for blame tests: `wrong_doc`, `bad_percent` or `early_stop`. |
| `ARIADNE_E2E_PORT` | `scripts/e2e.sh` | `4399` | Port of the collector that the end-to-end script starts. |
| `SCIP_PYTHON_VERSION` | `scripts/scip-index.sh` | `0.6.8` | Version of `@sourcegraph/scip-python` that `npx` runs. |
| `TMPDIR` | `scripts/e2e.sh` | `/tmp` | Directory to which the end-to-end script writes its run graph, SCIP index and forward graph. |

`instrument()` gives the endpoint to the exporter explicitly. Thus, the standard `OTEL_EXPORTER_OTLP_ENDPOINT` and `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT` variables have no effect on it. Use `ARIADNE_COLLECTOR_ENDPOINT`.

## Collector HTTP API

`ariadne-trace-collector` serves HTTP without encryption and without authentication. It keeps the runs in memory. When it stops, you lose the runs.

| Route | Request | Response |
| --- | --- | --- |
| `GET /healthz` | | `200 ok` |
| `POST /v1/traces` | An OTLP/HTTP trace export (`ExportTraceServiceRequest`). `content-type: application/x-protobuf` or `application/json`. The collector accepts `content-encoding: gzip`. The maximum size is 32 MiB after decompression. | `200` with an `ExportTraceServiceResponse` in the encoding of the request. `415` for a different content type, `413` if the export is too large, `400` if it does not decode. |
| `GET /v1/runs` | | JSON array of run summaries, with the newest first: `id` (the trace id), `service`, `span_count`, `start_unix_nano`, `end_unix_nano`. |
| `GET /v1/runs/{id}` | | The run graph as JSON: `run`, `steps`, `agents`, `tools`, `edges`. `404` for an unknown id. |

For each request, the collector makes the run graph again from all the spans of its trace. Thus, the graph includes spans that arrive late.

**Run graph fields.**

- `run` has `id`, `service`, `agent_version`, `task_id`, `input`, `final_output`, `outcome` (`pass`, `fail` or `unknown`), a start time and an end time.
- Each step has `id`, `run_id`, `kind`, `name`, `schema` (the convention of its span), `input`, `output`, times and `error`. It can also have a `code` location (`file`, `function`, `line`). It keeps the remaining `attributes` of the span. Some kinds have more fields, such as `tool_call_id` on tools.
- The step kinds are `llm`, `tool`, `agent`, `workflow`, `node`, `handoff`, `retrieval`, `memory`, `guardrail` and `plan`. There are more kinds when conventions add them (refer to `StepKind` in `crates/ariadne-trace-model/src/lib.rs`).
- The runtime edges are `PARENT_OF` (span tree, steps only) and `FOLLOWS` (time sequence).

The [design spec](design-spec.md#graph-data-model) gives the full model.

## Command-line tools

All tools print JSON to stdout and diagnostics to stderr. If there is an error, the exit code is not zero. Run the tools with `cargo run -p <crate> -- <args>`. After `cargo build`, you can also run them from `target/debug/`.

### `ariadne-trace-collector`

This tool has no arguments. Configure it with `ARIADNE_COLLECTOR_ADDR` and `RUST_LOG`.

### `ariadne-trace-forward`

```
ariadne-trace-forward --src <dir> [--scip index.scip] --run <file>... [--labels labels.json] [--tiers]
```

| Flag | Meaning |
| --- | --- |
| `--src <dir>` | Mandatory. Root of the Python source of the agent. The code locations on steps must be relative to this directory. |
| `--scip <file>` | A scip-python index of the same source (from `scripts/scip-index.sh`). It makes the call resolution exact. |
| `--run <file>` | You can use this flag more than one time. A run graph from `GET /v1/runs/{id}`, or an OTLP export. The tool reads `.json` as OTLP JSON and all other files as protobuf. Each trace in an export becomes a run. |
| `--labels <file>` | Hand labels that give the expected static node for each step. Adds `metrics` (precision and recall) to the output. Format: `adapters/langgraph/reference_agent/match_labels.json`. |
| `--tiers` | With `--labels`, also measures each match tier independently (`no_registered_name`, `code_location_only`, `signature_only`). |

Output: `{"static": ..., "forward": {"nodes", "edges", "matches", "methods", "runs"}, "metrics": ...}`. For node ids, coverage and match tiers, refer to [forward flow graph](forward-graph.md).

### `ariadne-trace-static`

```
ariadne-trace-static <source root> [--scip index.scip]
```

This tool prints the static code map: `root`, `nodes`, `edges`, and `scip` (which tells you if the tool used an index).

### `ariadne-trace-blame`

```
ariadne-trace-blame runs --run <file>... [--expect TEXT] [--spectrum output|coverage|off] [judge options] [--top-k N]
ariadne-trace-blame bench --data <dir> [judge options] [--reference on|off] [--step-base auto|0|1]
    [--system NAME] [--every K] [--limit N] [--out predictions.jsonl] [--max-chars N]
ariadne-trace-blame table --result NAME=report.json [--result ...]
```

- `runs` blames the failed runs of a suite. It prints one JSON report for each run (causal path, scores, ranked suspects).
- `bench` measures blame on a Who&When directory or a TraceElephant directory. It prints agent accuracy, step accuracy and top-3 step accuracy.
- `table` changes `bench` reports into a markdown table.

| Flag | Meaning |
| --- | --- |
| `--run <file>` | You can use this flag more than one time. OTLP exports or run graphs, as for `ariadne-trace-forward`. |
| `--expect TEXT` | A run passes when its final output contains TEXT. The spectrum uses this. |
| `--spectrum` | Spectrum key: `output` (default), `coverage`, or `off`. |
| `--judge` | `none` (default), `count` (free dry run that adds the prompt sizes), `anthropic`, `openai`, or `agentracer`. |
| `--mode` | `all-at-once` (default) or `step-by-step`. |
| `--audit on\|off` | Adds the LLM handoff audit (default off). You cannot use it with `agentracer`. |
| `--cache <file>` | JSONL cache of judge replies. A rerun does not pay two times. |
| `--max-calls N` | Hard cap on paid judge calls (default 50). |
| `--max-usd X` | Stops when the usage that a Claude judge reports gets to X dollars. |
| `--reference on\|off` | `bench`: shows the correct answer or the test outcome to the judge (default on). |
| `--step-base` | `bench`: tells if the first labelled step is 0 or 1 (default `auto`). |
| `--system`, `--every`, `--limit` | `bench`: uses only one system, each K-th case, or the first N cases. |
| `--out <file>` | `bench`: predictions in the `evaluate.py` format of TraceElephant. |
| `--max-chars N` | Number of characters for each step field in judge prompts (default 4000). |

Refer to [reverse trace and blame](reverse-trace.md) and [benchmarks](benchmarks.md).

### `dump` example (`ariadne-trace-ingest`)

```
cargo run -p ariadne-trace-ingest --example dump -- <export.pb|export.json>
```

This example prints the run graph of each trace in an OTLP export file. A collector is not necessary.

### Scripts

| Script | What it does |
| --- | --- |
| `scripts/e2e.sh` | Builds and starts the collector, runs the reference agent against it, and does a check of the run graph. Then it makes the forward graph and does a check of precision and recall. Refer to [development](development.md#end-to-end-test). |
| `scripts/e2e-adk.sh` | Does the same for Google ADK. It runs the reference agent with the two span sources, then the ADK 2 workflow app (Workflow, MCP toolset, A2A agent). Refer to [google-adk.md](google-adk.md). |
| `scripts/bench-blame.sh fetch\|run\|table` | Downloads Who&When and TraceElephant, runs one blame benchmark configuration, or prints all results as a table. Refer to [benchmarks](benchmarks.md#run-the-benchmarks). |
| `scripts/scip-index.sh <src> [out.scip]` | Runs scip-python on a Python source tree and prints the output path. If the tree has a `pyproject.toml`, the script uses its `uv` environment. You must have Node.js. The default output is `<src>/index.scip`. |

## Python adapter API

The package is `ariadne-trace-langgraph`. The module is `ariadne_trace_langgraph` (source in `adapters/langgraph/src`).

| Name | Signature | What it does |
| --- | --- | --- |
| `instrument` | `instrument(service_name, endpoint=None, agent_version=None, exporter=None, batch=True) -> TracerProvider` | Installs the OpenInference LangChain instrumentor with a new tracer provider and an OTLP/HTTP exporter (or the `exporter` that you give). Sets the resource attributes `service.name`, `ariadne.framework=langgraph` and, if known, `ariadne.agent.version`. If you call it again, it replaces the previous instrumentation. Call `shutdown()` on the result before the exit. |
| `uninstrument` | `uninstrument() -> None` | Removes the instrumentation. |
| `code_location` | decorator | Each time the function runs, stamps the current span with `code.file.path` (relative to the working directory), `code.function.name` and `code.line.number`. Use it for node functions and tool functions (below `@tool`), sync or async. |
| `DEFAULT_ENDPOINT` | `"http://127.0.0.1:4318/v1/traces"` | |

### Google ADK

The package is `ariadne-trace-adk`. The module is `ariadne_trace_adk` (source in `adapters/adk/src`; guide in [google-adk.md](google-adk.md)).

| Name | Signature | What it does |
| --- | --- | --- |
| `instrument` | `instrument(service_name, endpoint=None, agent_version=None, exporter=None, batch=True, mode="openinference", capture_content=True, a2a=True) -> TracerProvider` | The same as above, with `ariadne.framework=google-adk`. `mode="openinference"` installs the OpenInference Google ADK instrumentor. `mode="native"` exports the GenAI spans of ADK, starts their content capture (`capture_content`) and installs the provider globally. `a2a=True` also calls `instrument_a2a()`. The adapter does not export the internal spans of the A2A SDK. |
| `uninstrument` | `uninstrument() -> None` | Removes the instrumentation, and also the A2A patches. |
| `code_location` | decorator | The same as above, for ADK function tools and workflow function nodes. It is optional, because ADK steps also match by registered name. |
| `instrument_a2a` | `instrument_a2a() -> bool` | Carries the trace across ADK A2A calls in this process. Each `RemoteA2aAgent` sends `traceparent`, and the A2A executor of ADK (behind `to_a2a`) continues it. Run it in the caller and in the server. It is idempotent. It returns `False` if `google-adk[a2a]` is not installed. |
| `uninstrument_a2a` | `uninstrument_a2a() -> None` | Reverses `instrument_a2a()`. |
| `traced_httpx_client` | `traced_httpx_client(**httpx_kwargs) -> httpx.AsyncClient` | An `httpx.AsyncClient` that sends the W3C `traceparent` header. Use it for A2A clients that are not from ADK. |
| `trace_context_middleware` | `trace_context_middleware(asgi_app) -> asgi_app` | ASGI wrapper that continues the trace of the caller from `traceparent`. Use it for A2A servers that are not from ADK. |

## Span attributes that Ariadne reads

Ingest reads the OTel GenAI conventions (`gen_ai.*`) and the OpenInference conventions (`openinference.span.kind`, `llm.*`, `tool.*`, `input.value`, `output.value`, ...). It also reads these attributes:

| Attribute | Where | Meaning |
| --- | --- | --- |
| `service.name`, `service.version` | resource | The `service` of the run. If there is no other agent version, ingest uses `service.version` |
| `ariadne.agent.version` | resource | The `agent_version` of the run |
| `ariadne.framework` | resource | The agent framework (`langgraph` or `google-adk` from the adapters) |
| `ariadne.task.id` | root span or resource | The `task_id` of the run |
| `ariadne.run.outcome` | root span or resource | `pass` or `fail`. All other values are `unknown` |
| `code.file.path`, `code.function.name`, `code.line.number` | step span | The `code` location of the step. The code-location match of the forward graph uses it |

The attribute keys are in `crates/ariadne-trace-ingest/src/lib.rs` (`keys`).
