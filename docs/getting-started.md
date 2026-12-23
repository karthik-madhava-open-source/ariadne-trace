# Get started

This guide starts with a new clone and ends with a forward flow graph of your own LangGraph agent. It tells you about the parts on `main` for span ingest and the run graph (step 1), and for the forward flow graph (step 2). The reverse trace and blame (step 3) are also on `main`. To use them, refer to [reverse trace and blame](reverse-trace.md). Record and replay (step 4) is not built at this time. Refer to the [design spec](design-spec.md#roadmap).

For command flags, HTTP routes and environment variables, refer to the [reference](reference.md). To change Ariadne Trace itself, refer to [development](development.md).

## Contents

- [How the parts connect](#how-the-parts-connect)
- [Prerequisites](#prerequisites)
- [Build](#build)
- [Use the reference agent](#use-the-reference-agent)
- [Instrument your own LangGraph agent](#instrument-your-own-langgraph-agent)
- [Build the forward flow graph](#build-the-forward-flow-graph)
- [Troubleshooting](#troubleshooting)

## How the parts connect

```
your LangGraph agent
  + ariadne_trace_langgraph (Python)  ──OTLP/HTTP──▶  ariadne-trace-collector  ──▶  GET /v1/runs/{id}
                                                       (Rust, port 4318)            run graph (JSON)
                                                                                         │
your agent's source ──▶ ariadne-trace-forward (Rust CLI) ◀───────────────────────────────┘
                         static code map + runs ──▶ forward flow graph (JSON)
```

1. The **adapter** (`ariadne_trace_langgraph`) instruments LangChain and LangGraph with OpenInference. It stamps node spans and tool spans with their source location. Then it exports the spans over OTLP/HTTP.
2. The **collector** (`ariadne-trace-collector`) receives the spans and changes each trace into a **run graph**. The run graph contains the run, its steps (workflow, graph nodes, model calls, tool calls), the agents, the tools and the edges.
3. The **forward CLI** (`ariadne-trace-forward`) parses the source of your agent. It finds the LangGraph graphs, nodes, routers, tools and models. Then it puts the runs on top of that map. Each node and each edge shows if a run hit it, if no run hit it, or if it is only in the runtime data.

The collector also accepts standard OTel GenAI spans from all OTLP exporters. Thus, the adapter is optional for ingest. But the adapter connects the steps to the code.

## Prerequisites

| Tool | Version | Necessary for |
| --- | --- | --- |
| [Rust](https://rustup.rs/) (`cargo`) | recent stable (CI uses `stable`; tested with 1.97) | To build the collector and the CLIs |
| Python | 3.11 or newer | The LangGraph adapter and your agent |
| [uv](https://docs.astral.sh/uv/) | any recent version | To run the adapter and the reference agent (you can also install the adapter with pip) |
| `curl` | any | To send requests to the collector |
| [Node.js](https://nodejs.org/) (`npx`) | 18 or newer | Optional: the SCIP index from scip-python, for more accurate call resolution |

`protoc`, a database and a cloud account are not necessary. The collector keeps the runs in memory.

## Build

```sh
git clone https://github.com/karthik-madhava-open-source/ariadne-trace.git
cd ariadne-trace
cargo build --workspace            # debug build, about 30 s on a laptop the first time
cargo build --workspace --release  # optional: optimised binaries in target/release/
```

This makes three binaries in `target/debug/` (or `target/release/`):

| Binary | Crate | What it does |
| --- | --- | --- |
| `ariadne-trace-collector` | `ariadne-trace-collector` | OTLP/HTTP receiver and run-graph API |
| `ariadne-trace-forward` | `ariadne-trace-forward` | Makes the forward flow graph from source and runs. Compares the matches with labels |
| `ariadne-trace-static` | `ariadne-trace-static` | Prints the static code map of a source tree |

The examples that follow use `cargo run -p <crate> --`, which builds the crate when necessary. As an alternative, you can call the binaries directly.

## Use the reference agent

The repository includes a small LangGraph research assistant in `adapters/langgraph/reference_agent`. Its model is scripted. Thus, it runs offline without an API key, and the trace always has the same shape.

**1. Start the collector** in one terminal. It listens on `127.0.0.1:4318`, the standard OTLP/HTTP port:

```sh
cargo run -p ariadne-trace-collector
```

Make sure that the collector operates:

```sh
curl -s localhost:4318/healthz     # ok
```

**2. Run the agent** in a second terminal. At the first use, `uv run` creates the virtual environment and installs the adapter:

```sh
cd adapters/langgraph
uv run python -m reference_agent.agent "What is 17% of the 2025 revenue?"
uv run python -m reference_agent.agent "What was the headcount at the end of 2025?"
```

Each run prints its answer as JSON and sends its spans to the collector.

**3. Look at the runs.** `GET /v1/runs` lists them. The newest run is first:

```sh
curl -s localhost:4318/v1/runs
```

```json
[
  {"id": "12806d4b0c811ab3b49a9756a635a74f", "service": "langgraph-reference-agent", "span_count": 11, ...},
  {"id": "d6e19a5949d149a244268e7dcb59f35a", "service": "langgraph-reference-agent", "span_count": 16, ...}
]
```

`GET /v1/runs/{id}` gives the run graph for one run. Save the two runs for the next step:

```sh
for id in $(curl -s localhost:4318/v1/runs | python3 -c 'import json,sys; [print(r["id"]) for r in json.load(sys.stdin)]'); do
  curl -s "localhost:4318/v1/runs/$id" > "run-$id.json"
done
```

A run graph has `run`, `steps`, `agents`, `tools` and `edges`. Each step has a `kind` (`workflow`, `node`, `llm`, `tool`, ...), a `name`, its input, its output and its times. If the adapter stamped the step, it also has a `code` location:

```json
{"kind": "node", "name": "planner", "code": {"file": "reference_agent/agent.py", "function": "planner", "line": 141}, ...}
```

**4. Make the forward flow graph** from the agent source and the saved runs. Run this command from the repository root:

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

`--labels` and `--tiers` are only for the reference agent, because a person labelled its matches. Do not use them for your own agent. [Build the forward flow graph](#build-the-forward-flow-graph) gives more data about the output.

To stop the collector, push Ctrl-C. The collector keeps the runs only in memory. When it stops, you lose the runs.

## Instrument your own LangGraph agent

**1. Install the adapter** in the environment of your agent. It is not on PyPI at this time. Install it from a clone of this repository:

```sh
uv add /path/to/ariadne-trace/adapters/langgraph        # uv project
pip install /path/to/ariadne-trace/adapters/langgraph   # or pip, in your virtualenv
```

This also installs `langgraph`, `langchain-core`, the OpenInference LangChain instrumentor, the OpenTelemetry SDK and the OTLP/HTTP exporter.

**2. Call `instrument()` one time at start-up. Put `@code_location` on the node functions and tool functions:**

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

Each part has this function:

- `instrument(service_name=...)` installs the OpenInference LangChain instrumentor and an OTLP/HTTP exporter. It returns the `TracerProvider`. Call it before you build or invoke the graph. It sends the spans to `$ARIADNE_COLLECTOR_ENDPOINT`. If that variable is not set, it uses `http://127.0.0.1:4318/v1/traces`. The optional arguments are:
  - `endpoint`
  - `agent_version`
  - `exporter`: any OTel `SpanExporter`, for example an in-memory exporter in tests
  - `batch`: with `False`, the exporter sends each span when the span ends
- `@code_location` stamps the span of the node or tool with `code.file.path`, `code.function.name` and `code.line.number`. The forward graph uses these attributes to connect steps to code when the names are not sufficient. The decorator operates on sync functions and async functions. On a tool, put it **below** `@tool`:

  ```python
  @tool
  @code_location
  def search_docs(query: str) -> str: ...
  ```

- `provider.shutdown()` flushes the batch exporter. Without this call, a short script can exit before it sends its spans.

**3. Tag the runs (optional).** Set these variables when you start the agent:

```sh
export ARIADNE_AGENT_VERSION="$(git rev-parse --short HEAD)"   # which version of the agent ran
export OTEL_RESOURCE_ATTRIBUTES="ariadne.task.id=task-17,ariadne.run.outcome=fail"
```

`ariadne.task.id` puts runs of the same task in one group. `ariadne.run.outcome` (`pass` or `fail`) records if the run was correct. The run shows the two values (`task_id`, `outcome`). You can also set them as attributes on the root span.

**4. Run the agent** while the collector operates. Start the agent **from the directory that you will use as `--src`**. Usually, this is the root of your project. `@code_location` records file paths relative to the working directory. The forward graph compares them with paths relative to `--src`.

```sh
cd /path/to/my-agent
uv run python -m my_agent.graph
curl -s localhost:4318/v1/runs
```

### Send spans without the adapter

The collector accepts all OTLP/HTTP trace exports on `POST /v1/traces`. The format can be protobuf (`application/x-protobuf`) or JSON (`application/json`), with optional gzip compression. The collector reads the OTel GenAI semantic conventions (`gen_ai.*`) and OpenInference (`openinference.span.kind`, `llm.*`, `tool.*`). Point an OTLP exporter at `http://<host>:4318/v1/traces`. This example uses a saved export file:

```sh
curl -s -H 'content-type: application/json' \
  --data-binary @crates/ariadne-trace-ingest/tests/fixtures/genai_semconv.json \
  localhost:4318/v1/traces
```

Spans from other exporters make a run graph. But if the spans have no `code.*` attributes, the steps connect to code only by name or signature.

To examine an export file without a collector, print its run graphs directly:

```sh
cargo run -p ariadne-trace-ingest --example dump -- path/to/export.pb    # or .json
```

## Build the forward flow graph

```sh
cargo run -p ariadne-trace-forward -- --src /path/to/my-agent --run run-<id>.json > forward.json
```

- `--src` is the root of the Python source of your agent. The paths in the output are relative to it.
- `--run` accepts a run graph that you saved from `GET /v1/runs/{id}`, or an OTLP export file (`.pb` protobuf, or `.json` OTLP JSON). You can use it more than one time. An export file can contain more than one trace. Each trace becomes a run.
- `--scip` (optional) is a SCIP index of the same source. Refer to the section about SCIP below.

The JSON on stdout has three parts:

| Key | Contents |
| --- | --- |
| `static` | The static code map: modules, functions, classes, and the LangGraph constructs (`graph:`, `node:`, `router:`, `tool:`, `model:`) with their edges |
| `forward` | `nodes` and `edges` of the merged graph. Each has `coverage` (`hit`, `unhit` or `runtime_only`), hit counts, run counts and latency. `matches` connects each step to a static node, with the method and the confidence. `methods` gives the number of steps that each match tier matched |
| `metrics` | Match precision and recall, only when you use `--labels` |

For example, this command lists the LangGraph constructs and shows if your runs hit them:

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

An `unhit` construct is a path that no run used. The cause is dead code or a missing test. A `runtime_only` node (`runtime:<kind>:<name>`) is a step that has no static node, such as a tool that the agent creates dynamically. [Forward flow graph](forward-graph.md) gives the node ids, the match tiers and the limits.

### More accurate call resolution with SCIP

Without an index, calls resolve by name in a file and through imports, with confidence 0.5. With a [SCIP](https://github.com/sourcegraph/scip) index from scip-python, they resolve exactly (confidence 1.0). For this, you must have Node.js:

```sh
scripts/scip-index.sh /path/to/my-agent /tmp/my-agent.scip
cargo run -p ariadne-trace-forward -- --src /path/to/my-agent --scip /tmp/my-agent.scip --run run-<id>.json > forward.json
```

If the script finds a `pyproject.toml`, it runs scip-python in the `uv` environment of the agent. Thus, the installed packages resolve. To use a different scip-python release, set `SCIP_PYTHON_VERSION`.

### Only the static map

To see what the static pass finds in a source tree, without runs:

```sh
cargo run -p ariadne-trace-static -- /path/to/my-agent [--scip index.scip] > static.json
```

## Troubleshooting

**`curl: (7) Failed to connect to localhost port 4318`.** The collector does not operate, or it listens on a different address. Examine `ARIADNE_COLLECTOR_ADDR`.

**`GET /v1/runs` is empty after the agent ran.** The agent stopped before the batch exporter flushed. Call `provider.shutdown()` before the exit. Also, if `ARIADNE_COLLECTOR_ENDPOINT` is set, make sure that it is the full URL with `/v1/traces`.

**The agent runs in a container and the collector is on the host.** By default, the collector binds to `127.0.0.1`. Start it with `ARIADNE_COLLECTOR_ADDR=0.0.0.0:4318`. Then point `ARIADNE_COLLECTOR_ENDPOINT` at the host. **Warning:** The collector has no authentication at this time. Use this setting only on a network that you trust.

**Steps have no `code` field.** The node function or tool function does not have `@code_location`. Or, on a tool, the decorator is above `@tool` and not below it. Model calls and `ToolNode` nodes never have a code location. They match by name.

**Many nodes are `runtime_only`.** Usually, `--src` does not agree with the directory in which the agent ran. Then the file paths are different. A second possible cause is a graph that the static pass cannot follow. Examples are nodes that a loop adds, and helpers such as `add_sequence`. Refer to [limits](forward-graph.md#limits-and-follow-ups).

**`415 Unsupported Media Type` from `POST /v1/traces`.** Set `content-type` to `application/x-protobuf` or `application/json`.
