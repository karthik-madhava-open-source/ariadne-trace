# Getting started

This guide takes you from a fresh clone to a forward flow graph of your own LangGraph agent. It covers what is on `main` today: span ingest and the run graph (step 1) and the forward flow graph (step 2). The reverse trace and blame (step 3) and record and replay (step 4) are still being built; see the [design spec](design-spec.md#roadmap).

For command flags, HTTP routes and environment variables, see the [reference](reference.md). To work on Ariadne Trace itself, see [development](development.md).

## Contents

- [How the pieces fit](#how-the-pieces-fit)
- [Prerequisites](#prerequisites)
- [Build](#build)
- [Try it with the reference agent](#try-it-with-the-reference-agent)
- [Instrument your own LangGraph agent](#instrument-your-own-langgraph-agent)
- [Build the forward flow graph](#build-the-forward-flow-graph)
- [Troubleshooting](#troubleshooting)

## How the pieces fit

```
your LangGraph agent
  + ariadne_trace_langgraph (Python)  ──OTLP/HTTP──▶  ariadne-trace-collector  ──▶  GET /v1/runs/{id}
                                                       (Rust, port 4318)            run graph (JSON)
                                                                                         │
your agent's source ──▶ ariadne-trace-forward (Rust CLI) ◀───────────────────────────────┘
                         static code map + runs ──▶ forward flow graph (JSON)
```

1. The **adapter** (`ariadne_trace_langgraph`) instruments LangChain and LangGraph with OpenInference, stamps node and tool spans with their source location, and exports the spans over OTLP/HTTP.
2. The **collector** (`ariadne-trace-collector`) receives the spans and turns each trace into a **run graph**: the run, its steps (workflow, graph nodes, model calls, tool calls), agents, tools and edges.
3. The **forward CLI** (`ariadne-trace-forward`) parses your agent's source, finds the LangGraph graphs, nodes, routers, tools and models in it, and lays the runs over that map. Each node and edge says whether it was hit, never hit, or seen only at runtime.

The collector also accepts plain OTel GenAI spans from any OTLP exporter, so the adapter is optional for ingest. It is what links steps to code.

## Prerequisites

| Tool | Version | Needed for |
| --- | --- | --- |
| [Rust](https://rustup.rs/) (`cargo`) | recent stable (CI uses `stable`; tested with 1.97) | Building the collector and CLIs |
| Python | 3.11 or newer | The LangGraph adapter and your agent |
| [uv](https://docs.astral.sh/uv/) | any recent version | Running the adapter and the reference agent (pip also works for installing the adapter) |
| `curl` | any | Querying the collector |
| [Node.js](https://nodejs.org/) (`npx`) | 18 or newer | Optional: SCIP indexing with scip-python, for more accurate call resolution |

No `protoc`, database or cloud account is needed. The collector keeps runs in memory.

## Build

```sh
git clone https://github.com/karthik-madhava-open-source/ariadne-trace.git
cd ariadne-trace
cargo build --workspace            # debug build, about 30 s on a laptop the first time
cargo build --workspace --release  # optional: optimised binaries in target/release/
```

This builds three binaries in `target/debug/` (or `target/release/`):

| Binary | Crate | What it does |
| --- | --- | --- |
| `ariadne-trace-collector` | `ariadne-trace-collector` | OTLP/HTTP receiver and run-graph API |
| `ariadne-trace-forward` | `ariadne-trace-forward` | Builds the forward flow graph from source plus runs, and scores matching against labels |
| `ariadne-trace-static` | `ariadne-trace-static` | Prints the static code map of a source tree |

The examples below use `cargo run -p <crate> --`, which builds on demand. You can call the binaries directly instead.

## Try it with the reference agent

The repository includes a small LangGraph research assistant in `adapters/langgraph/reference_agent`. Its model is scripted, so it runs offline with no API key and always produces the same trace shape.

**1. Start the collector** in one terminal. It listens on `127.0.0.1:4318`, the standard OTLP/HTTP port:

```sh
cargo run -p ariadne-trace-collector
```

Check it is up:

```sh
curl -s localhost:4318/healthz     # ok
```

**2. Run the agent** in a second terminal. `uv run` creates the virtual environment and installs the adapter on first use:

```sh
cd adapters/langgraph
uv run python -m reference_agent.agent "What is 17% of the 2025 revenue?"
uv run python -m reference_agent.agent "What was the headcount at the end of 2025?"
```

Each run prints its answer as JSON and sends its spans to the collector.

**3. Look at the runs.** `GET /v1/runs` lists them, newest first:

```sh
curl -s localhost:4318/v1/runs
```

```json
[
  {"id": "12806d4b0c811ab3b49a9756a635a74f", "service": "langgraph-reference-agent", "span_count": 11, ...},
  {"id": "d6e19a5949d149a244268e7dcb59f35a", "service": "langgraph-reference-agent", "span_count": 16, ...}
]
```

`GET /v1/runs/{id}` returns the run graph for one run. Save both runs for the next step:

```sh
for id in $(curl -s localhost:4318/v1/runs | python3 -c 'import json,sys; [print(r["id"]) for r in json.load(sys.stdin)]'); do
  curl -s "localhost:4318/v1/runs/$id" > "run-$id.json"
done
```

A run graph has `run`, `steps`, `agents`, `tools` and `edges`. Each step has a `kind` (`workflow`, `node`, `llm`, `tool`, ...), a `name`, its input and output, timings, and, where the adapter stamped it, a `code` location:

```json
{"kind": "node", "name": "planner", "code": {"file": "reference_agent/agent.py", "function": "planner", "line": 141}, ...}
```

**4. Build the forward flow graph** from the agent's source and the saved runs. Run this from the repository root:

```sh
cargo run -p ariadne-trace-forward -- --src adapters/langgraph \
  --run run-12806d4b0c811ab3b49a9756a635a74f.json --run run-d6e19a5949d149a244268e7dcb59f35a.json \
  --labels adapters/langgraph/reference_agent/match_labels.json --tiers > forward.json
```

The summary goes to stderr:

```
2 runs, 27 steps; static: 11 constructs (0 never hit), 73 edges; runtime-only nodes: 0
match methods: {"code_location": 5, "registered_name": 22}
                 all: precision 1.000, recall 1.000 (27 labelled steps)
  code_location_only: precision 1.000, recall 0.556 (27 labelled steps)
  ...
```

`--labels` and `--tiers` only apply to the reference agent, which has hand-labelled matches. For your own agent, leave them out. [Build the forward flow graph](#build-the-forward-flow-graph) explains the output.

Stop the collector with Ctrl-C. Runs are kept in memory only, so they are gone when it stops.

## Instrument your own LangGraph agent

**1. Install the adapter** into your agent's environment. It is not on PyPI yet, so install it from a clone of this repository:

```sh
uv add /path/to/ariadne-trace/adapters/langgraph        # uv project
pip install /path/to/ariadne-trace/adapters/langgraph   # or pip, in your virtualenv
```

It brings in `langgraph`, `langchain-core`, the OpenInference LangChain instrumentor and the OpenTelemetry SDK and OTLP/HTTP exporter.

**2. Call `instrument()` once at start-up, and `@code_location` on node and tool functions:**

```python
from typing import TypedDict

from langgraph.graph import END, START, StateGraph

from ariadne_trace_langgraph import code_location, instrument


class State(TypedDict):
    question: str
    answer: str


@code_location
def lookup(state: State) -> dict:
    return {"answer": f"looked up: {state['question']}"}


@code_location
def respond(state: State) -> dict:
    return {"answer": state["answer"].upper()}


def build_graph():
    g = StateGraph(State)
    g.add_node("lookup", lookup)
    g.add_node("respond", respond)
    g.add_edge(START, "lookup")
    g.add_edge("lookup", "respond")
    g.add_edge("respond", END)
    return g.compile()


if __name__ == "__main__":
    provider = instrument(service_name="my-agent")
    try:
        print(build_graph().invoke({"question": "hello"}))
    finally:
        provider.shutdown()   # flush spans before the process exits
```

What each part does:

- `instrument(service_name=...)` installs the OpenInference LangChain instrumentor and an OTLP/HTTP exporter, and returns the `TracerProvider`. Call it before you build or invoke the graph. It sends to `$ARIADNE_COLLECTOR_ENDPOINT`, or `http://127.0.0.1:4318/v1/traces` when that is unset. Optional arguments: `endpoint`, `agent_version`, `exporter` (any OTel `SpanExporter`, for example an in-memory one in tests) and `batch` (`False` exports each span as it ends).
- `@code_location` stamps the span of the node or tool with `code.file.path`, `code.function.name` and `code.line.number`. The forward graph uses these to link steps to code when names alone are not enough. It works on sync and async functions. On a tool, put it **under** `@tool`:

  ```python
  @tool
  @code_location
  def search_docs(query: str) -> str: ...
  ```

- `provider.shutdown()` flushes the batch exporter. Without it, a short-lived script can exit before its spans are sent.

**3. Tag runs (optional).** Set these when you start the agent:

```sh
export ARIADNE_AGENT_VERSION="$(git rev-parse --short HEAD)"   # which version of the agent ran
export OTEL_RESOURCE_ATTRIBUTES="ariadne.task.id=task-17,ariadne.run.outcome=fail"
```

`ariadne.task.id` groups runs of the same task, and `ariadne.run.outcome` (`pass` or `fail`) records whether the run was right. Both appear on the run (`task_id`, `outcome`). You can also set them as attributes on the root span.

**4. Run the agent** with the collector running, **from the directory you will pass as `--src`** (usually your project root). `@code_location` records file paths relative to the working directory, and the forward graph matches them against paths relative to `--src`.

```sh
cd /path/to/my-agent
uv run python -m my_agent.graph
curl -s localhost:4318/v1/runs
```

### Sending spans without the adapter

The collector accepts any OTLP/HTTP trace export on `POST /v1/traces`, as protobuf (`application/x-protobuf`) or JSON (`application/json`), optionally gzip-compressed. It understands both the OTel GenAI semantic conventions (`gen_ai.*`) and OpenInference (`openinference.span.kind`, `llm.*`, `tool.*`). Point any OTLP exporter at `http://<host>:4318/v1/traces`. For example, with a saved export file:

```sh
curl -s -H 'content-type: application/json' \
  --data-binary @crates/ariadne-trace-ingest/tests/fixtures/genai_semconv.json \
  localhost:4318/v1/traces
```

Spans from other exporters build a run graph, but steps only link to code by name or signature unless they carry `code.*` attributes.

To inspect an export file without a collector, print its run graphs directly:

```sh
cargo run -p ariadne-trace-ingest --example dump -- path/to/export.pb    # or .json
```

## Build the forward flow graph

```sh
cargo run -p ariadne-trace-forward -- --src /path/to/my-agent --run run-<id>.json > forward.json
```

- `--src` is the root of your agent's Python source. Paths in the output are relative to it.
- `--run` can repeat. It takes a run graph saved from `GET /v1/runs/{id}`, or an OTLP export file (`.pb` protobuf, or `.json` OTLP JSON). An export file can hold several traces; each becomes a run.
- `--scip` (optional) is a SCIP index of the same source. See below.

The JSON on stdout has three parts:

| Key | What it holds |
| --- | --- |
| `static` | The static code map: modules, functions, classes, and the LangGraph constructs (`graph:`, `node:`, `router:`, `tool:`, `model:`) with their edges |
| `forward` | `nodes` and `edges` of the merged graph, each with `coverage` (`hit`, `unhit` or `runtime_only`), hit and run counts and latency; `matches` (step to static node, with method and confidence); `methods` (how many steps each matching tier matched) |
| `metrics` | Match precision and recall, only when `--labels` is given |

For example, to list the LangGraph constructs and whether your runs reached them:

```sh
python3 -c '
import json
d = json.load(open("forward.json"))
for n in d["forward"]["nodes"]:
    if n.get("static_kind") not in ("module", "function", "class"):
        print(n["coverage"], n["hits"], n["id"])'
```

```
hit 1 graph:build_graph
hit 1 node:build_graph/__end__
hit 1 node:build_graph/__start__
hit 1 node:build_graph/lookup
hit 1 node:build_graph/respond
```

An `unhit` construct is a path no run took (dead code or a missing test). A `runtime_only` node (`runtime:<kind>:<name>`) is a step with no static counterpart, such as a dynamically created tool. [Forward flow graph](forward-graph.md) explains the node ids, the matching tiers and the current limits.

### More accurate call resolution with SCIP

Without an index, calls are resolved by name within a file and through imports, with confidence 0.5. A [SCIP](https://github.com/sourcegraph/scip) index from scip-python resolves them exactly (confidence 1.0). It needs Node.js:

```sh
scripts/scip-index.sh /path/to/my-agent /tmp/my-agent.scip
cargo run -p ariadne-trace-forward -- --src /path/to/my-agent --scip /tmp/my-agent.scip --run run-<id>.json > forward.json
```

The script runs scip-python inside the agent's `uv` environment when it finds a `pyproject.toml`, so installed packages resolve. Set `SCIP_PYTHON_VERSION` to pin another scip-python release.

### Only the static map

To see what the static pass finds in a source tree, without any runs:

```sh
cargo run -p ariadne-trace-static -- /path/to/my-agent [--scip index.scip] > static.json
```

## Troubleshooting

**`curl: (7) Failed to connect to localhost port 4318`.** The collector is not running, or it is listening elsewhere. Check `ARIADNE_COLLECTOR_ADDR`.

**`GET /v1/runs` is empty after the agent ran.** The agent exited before the batch exporter flushed: call `provider.shutdown()` before exit. Also check that `ARIADNE_COLLECTOR_ENDPOINT`, if set, is the full URL including `/v1/traces`.

**The agent runs in a container and the collector is on the host.** The collector binds to `127.0.0.1` by default. Start it with `ARIADNE_COLLECTOR_ADDR=0.0.0.0:4318` and point `ARIADNE_COLLECTOR_ENDPOINT` at the host. The collector has no authentication yet, so only expose it on a trusted network.

**Steps have no `code` field.** The node or tool function lacks `@code_location`, or on a tool it is above `@tool` instead of under it. Model calls and `ToolNode` nodes never carry a code location; they match by name.

**Many nodes are `runtime_only`.** Usually `--src` does not match where the agent ran (so file paths disagree), or the graph is built in a way the static pass does not follow yet, such as nodes added in a loop or through helpers like `add_sequence`. See [limits](forward-graph.md#limits-and-follow-ups).

**`415 Unsupported Media Type` from `POST /v1/traces`.** Set `content-type` to `application/x-protobuf` or `application/json`.
