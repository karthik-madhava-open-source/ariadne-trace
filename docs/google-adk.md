# Google ADK support

Ariadne Trace reads runs of agents that use the Google [Agent Development Kit](https://google.github.io/adk-docs/) (ADK, Python). It maps the runs to their source code, as it does for LangGraph. We tested it with `google-adk` 2.16 and `openinference-instrumentation-google-adk` 1.1.

| Part | Where | What it does |
| --- | --- | --- |
| Adapter | `adapters/adk` (`ariadne_trace_adk`) | Exports ADK spans over OTLP/HTTP to the collector, from one of the two span sources. Stamps tool spans with code locations |
| Reference agents | `adapters/adk/reference_agent` | Two deterministic, offline apps. In `agent.py`, an LLM coordinator hands off to a `SequentialAgent`. It contains a researcher that uses tools, and a writer. `workflow_app.py` (ADK 2) is a graph `Workflow`. It routes through a function node to an analyst that uses an MCP toolset, a remote A2A fact checker (`fact_checker.py`) and a reporter |
| Ingest | `crates/ariadne-trace-ingest` | Normalizes the two span sources into the same run graph |
| Static pass | `crates/ariadne-trace-static/src/adk.rs` | Finds apps, agents, sub-agents, hand-off targets, tools and models in the source. Also finds ADK 2 workflows, MCP toolsets and A2A links |
| Forward graph | `crates/ariadne-trace-forward` | Matches ADK steps to that map. Counts hand-offs, sub-agent calls, workflow routes, remote calls and tool calls |

## Instrument an ADK agent

```sh
pip install ./adapters/adk        # or: uv add --editable adapters/adk
```

```python
from ariadne_trace_adk import instrument, code_location

provider = instrument(service_name="my-agent")   # exports to ARIADNE_COLLECTOR_ENDPOINT

@code_location          # stamps the tool's span with file, function and line
def search_docs(query: str) -> str:
    """Search internal documents."""
    ...

agent = LlmAgent(name="researcher", model="gemini-2.5-flash", tools=[search_docs])
# ... run it with a Runner as usual ...

provider.shutdown()     # flush before exit
```

`instrument()` has the same arguments as the LangGraph adapter (`endpoint`, `agent_version`, `exporter`, `batch`). It also has `mode`:

| `mode` | Span source | Notes |
| --- | --- | --- |
| `"openinference"` (default) | The OpenInference Google ADK instrumentor: `invocation [app]`, `agent_run [agent]`, `call_llm`, `execute_tool <tool>` | Each span has `input.value` / `output.value`. Model spans and tool spans also have `gen_ai.*` attributes |
| `"native"` | The OTel GenAI spans of ADK: `invoke_workflow <root agent>`, `invoke_agent <agent>`, `generate_content <model>`, `execute_tool <tool>` | Sets `OTEL_SEMCONV_STABILITY_OPT_IN=gen_ai_latest_experimental` and `OTEL_INSTRUMENTATION_GENAI_CAPTURE_MESSAGE_CONTENT=SPAN_ONLY`, unless they are already set. Then the spans contain the messages, tool arguments and results. Installs the provider globally, because the ADK tracer reads the global provider |

It is possible that you already export the native ADK spans with your own OpenTelemetry setup. Then an adapter is not necessary. Do these steps:

1. Point the OTLP exporter at the collector.
2. Start the content capture as shown above.
3. Set the resource attribute `ariadne.framework=google-adk`.

`@code_location` is optional for ADK. ADK registers each agent, model and tool by name. Thus, the matcher connects them by name. The code location adds the file and the line for tools. The matcher also uses it when names are ambiguous.

Run the reference agent against a local collector:

```sh
cargo run -p ariadne-trace-collector &
cd adapters/adk
uv run python -m reference_agent.agent "What is 17% of the 2025 revenue?"            # OpenInference spans
uv run python -m reference_agent.agent --native "What is 17% of the 2025 revenue?"   # native ADK spans
uv run python -m reference_agent.workflow_app "What is 17% of the 2025 revenue?"     # ADK 2 workflow app
```

### Agent-to-agent (A2A) calls

The A2A client and server of ADK do not send the trace across the HTTP call. Without a correction, the spans of a remote agent start a new trace. Then one request shows as two runs that have no relation.

`instrument()` corrects this. Call it in the **two** processes: the process with the `RemoteA2aAgent`, and the process that serves the agent with `to_a2a`. Point the two processes at the same collector:

```python
# Caller process
from ariadne_trace_adk import instrument

provider = instrument(service_name="research-app")
reviewer = RemoteA2aAgent(name="reviewer", agent_card="http://localhost:8001/.well-known/agent-card.json")
# ... build and run the app as usual ...
```

```python
# Served agent's process
from ariadne_trace_adk import instrument

provider = instrument(service_name="reviewer")
app = to_a2a(reviewer_agent, port=8001)      # serve with uvicorn as usual
```

You do not change other parts of your code. With `a2a=True` (the default), `instrument()` patches the ADK classes. Thus, it operates for all agents, and it is not important how or where you build them:

- Each `RemoteA2aAgent` sends the W3C `traceparent` header. This is also true for an `httpx_client` that you supply.
- The A2A executor of ADK (which `to_a2a` serves) continues the trace of the caller while it runs the agent.

Then the workflow of the served agent is below the remote agent step of the caller, as one run:

```
agent    invoke_agent reviewer            (RemoteA2aAgent, caller process)
  workflow invoke_workflow reviewer_agent (served process)
    agent  invoke_agent reviewer_agent ...
```

The A2A SDK has its own internal spans (request handler, event queue). These spans are not agent steps, and the adapter does not export them. The host in the agent card must agree with the URL that the server gives. Use `localhost` on the two sides, or use the same IP.

**Without `instrument()`.** If you export ADK spans with your own OpenTelemetry setup, call `instrument_a2a()` one time in each process. It does only the A2A part. For an A2A client or server that is not from ADK, there are two more helpers:

| Helper | Side | Use |
| --- | --- | --- |
| `traced_httpx_client(**httpx_kwargs)` | caller | An `httpx.AsyncClient` that sends `traceparent`. Give it to each client that accepts one |
| `trace_context_middleware(asgi_app)` | server | Wraps an ASGI app. Then each request continues the trace of the caller |

`adapters/adk/reference_agent/workflow_app.py` and `fact_checker.py` use only `instrument()`. To run the checker as its own server: `uv run python -m reference_agent.fact_checker [--native]`.

## What ingest reads

The two sources give the same step tree for the reference agent (`crates/ariadne-trace-ingest/tests/google_adk.rs`):

```
workflow   invoke_workflow coordinator          | invocation [adk-reference-agent]
  agent    invoke_agent coordinator             | agent_run [coordinator]
    llm    generate_content scripted-coordinator| call_llm
    tool   execute_tool transfer_to_agent
  agent    invoke_agent research_pipeline       | agent_run [research_pipeline]
    agent  invoke_agent researcher ...
      llm / tool / llm / tool / llm
    agent  invoke_agent writer ...
      llm
```

- The step type comes from `gen_ai.operation.name` (`invoke_workflow`, `invoke_agent`, `generate_content`, `execute_tool`) or from `openinference.span.kind`. When a span has the two attributes, GenAI has priority. Then, if GenAI has no inputs and outputs, ingest uses `input.value` / `output.value` from OpenInference.
- After `transfer_to_agent`, ADK runs the target agent adjacent to the agent that handed off, and not below it. The forward graph counts this as a hand-off (refer to the edges below).
- Ingest reads the input and the final answer of a run as text. If the root span has them, ingest uses the root span (the runner arguments and the final event of OpenInference). If not, ingest uses the user message of the first model call and the answer of the last model call. This applies to native spans, because their `invoke_workflow` span has none of this data.
- ADK keeps a model span open while the tools of that model run. Ingest connects a tool call to the model call that requested it by tool-call id and start sequence. It does not use the end sequence.

### ADK 2: workflows, A2A and MCP

The workflow app adds three shapes. The app is `workflow_app.py`, and its tests in `google_adk.rs` have names that start with `adk2_*`:

```
workflow   invoke_workflow research_workflow    | invocation [adk-workflow-app] > invoke_workflow research_workflow
  node     invoke_node classify                   (a workflow function node)
  agent    invoke_agent analyst                 | agent_run [analyst]
    llm / tool find_passage (MCP) / llm / tool arithmetic / llm
  agent    invoke_agent fact_checker            | agent_run [fact_checker]   (RemoteA2aAgent)
    workflow invoke_workflow checker            | invocation [checker]       (the served agent, via traceparent)
      agent  invoke_agent checker ...
  agent    invoke_agent reporter ...
```

- `invoke_node <name>` spans are `node` steps. ADK emits them in the two modes. The OpenInference instrumentor does not wrap them.
- An OpenInference `invocation [...]` span is a workflow step, also when it is not the trace root. Thus, the invocation of a served A2A agent is a workflow step.
- MCP tools run as standard `execute_tool` spans with `gen_ai.tool.type=McpTool`. The transport spans of the MCP client (`MCP send ...`) are not steps.

## What the static pass finds

`adk.rs` reads the files that import from `google.adk`:

| Construct | Recognized from | Static node |
| --- | --- | --- |
| App | Root agent of `Runner(agent=...)`, `InMemoryRunner(...)`, `App(root_agent=...)`, or the module variable `root_agent` (which `adk run` / `adk web` load) | `graph:<root agent name>` |
| Agent | `Agent` / `LlmAgent`, `SequentialAgent`, `ParallelAgent`, `LoopAgent`, and user classes that derive from them or from `BaseAgent`. The call must have a literal `name=`. The code can assign the agent, nest it inline, or build it in a factory function | `agent:<name>` |
| Model | `model="gemini-..."`, `model=LiteLlm(model=...)`, a model object with a `model=` argument, or a variable that contains one | `model:<name>` |
| Tool | Functions in `tools=[...]`, `FunctionTool(f)`, `LongRunningFunctionTool(f)`, `AgentTool(agent=x)`, tools imported from `google.adk.tools`, and `transfer_to_agent` from ADK for agents that can hand off | `tool:<name>` |
| Workflow (ADK 2) | `Workflow(name=..., edges=[...])` | `graph:<name>`, and one `node:<workflow>/<member>` for each member |
| Workflow member | `START`, functions (`@node(name=...)` and `node(f, name=...)` give them a new name), agents, nested workflows | `node:<workflow>/<name>`. Its code unit is the `fn:`, `agent:` or `graph:` that it runs |
| MCP tool | `McpToolset(...)` / `MCPToolset(...)`, if its connection args give a server in the tree (a `.py` path or `-m module`). The server must be an `MCPServer(...)` / `FastMCP(...)` with `@server.tool()` functions. The static pass applies `tool_filter` and `tool_name_prefix` | `tool:<prefix_name>`, framework `mcp`. The code unit is the server function |
| Remote agent | `RemoteA2aAgent(name=..., agent_card=URL)` | `agent:<name>` |
| A2A app | `to_a2a(agent, port=...)` (the port is a literal or a variable; the ADK default is 8000) | `graph:<agent name>` |

Edges:

- `CALLS`: from an app to its root agent. From `SequentialAgent` / `ParallelAgent` / `LoopAgent` and custom agents to their sub-agents. From an agent to its model. From `AgentTool` to the agent that it wraps.
- `USES_TOOL`: from an agent, and from its model, to each tool.
- `MAY_ROUTE_TO`: between workflow members. The sources are each chain `(a, b, c)`, fan-out tuple `(a, (b, c))`, routing map `(a, {"route": b, ...})` and `Edge(from_node=..., to_node=...)`.
- `CALLS` (A2A): from a remote agent to the `to_a2a` app in the tree that uses the port of its agent card. The confidence is the reference confidence.
- `MAY_HANDOFF_TO`: from an LLM agent to the agents that `transfer_to_agent` can select. The ADK rules give these targets:
  - The sub-agents of the agent.
  - The parent, when the parent is an LLM agent, unless `disallow_transfer_to_parent=True`.
  - The peers, when the parent is an LLM agent, unless `disallow_transfer_to_peers=True`.

## Measured on the reference agent

The data is from three captured runs with 37 steps. Two runs use the revenue question, one with each span source. One run uses the headcount question with native spans. The labels are in `adapters/adk/reference_agent/match_labels.json`:

| Tiers in use | Precision | Recall | Notes |
| --- | --- | --- | --- |
| All | 1.000 | 1.000 | 36 by registered name. The OpenInference root span has the name of the app, and it matches by the agents below it |
| No registered names | 1.000 | 0.216 | Tools continue to match by name. Agents and model calls must have agent names |
| Code location only | 1.000 | 0.135 | Only tools have a code location |

The runs hit all static edges. These are the hand-off `coordinator → research_pipeline`, the calls of the pipeline to `researcher` and `writer`, the model of each agent, and each model-to-tool call. There are no runtime-only nodes or edges. The headcount run does not hit `tool:calculator`.

### ADK 2 workflow app

The data is from three captured runs with 32 steps. Two runs use the revenue question, one with each span source. One run uses an off-topic question with native spans, and the router declines it. The labels are in `adapters/adk/reference_agent/workflow_match_labels.json` (`crates/ariadne-trace-forward/tests/google_adk2.rs`).

- Precision and recall are 1.000. 31 steps match by registered name. The OpenInference root matches by signature.
- The graph counts each route (`classify → analyst` two times, `classify → decline` one time).
- The runs with the two span sources hit the remote call `fact_checker → graph:checker`.
- Each MCP tool call connects to `find_passage` in `docs_server.py`.
- Workflow members that are agents match their `node:` id. Thus, routes and agents agree.
- There are no runtime-only nodes or edges.

`scripts/e2e-adk.sh` runs the full path live (collector, the two span sources, SCIP, forward graph). CI also runs this script.

## Limits and follow-ups

- Agents and workflows must have a literal `name=`. If the code makes the name at runtime, the agent is runtime-only. The static pass does not follow workflow edges that a loop or a helper function builds.
- Some MCP servers are outside the source tree (a published package, `npx` servers, remote SSE / streamable HTTP servers). These servers give no static tool nodes, and their tool calls are runtime-only. The static pass does not expand OpenAPI toolsets and other toolsets.
- The static pass connects a remote agent only to an A2A app in the same tree, by port. An agent that a different location serves is a leaf. But its spans are part of the run when it uses `trace_context_middleware`.
- The static ids are names. Thus, if two apps in one tree use the same agent name or tool name, they share a node.
- A run can hand off to a target that the code does not declare, for example a peer that the code adds dynamically. Such hand-offs are runtime-only `MAY_HANDOFF_TO` edges.
- There is no support for the ADK TypeScript SDK and the ADK Java SDK. The static pass is only for Python.
