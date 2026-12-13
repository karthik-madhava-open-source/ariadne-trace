# Google ADK support

Ariadne Trace reads runs of agents built with Google's [Agent Development Kit](https://google.github.io/adk-docs/) (ADK, Python) and maps them onto their source code, the same way it does for LangGraph. Tested with `google-adk` 2.16 and `openinference-instrumentation-google-adk` 1.1.

| Part | Where | What it does |
| --- | --- | --- |
| Adapter | `adapters/adk` (`ariadne_trace_adk`) | Exports ADK spans over OTLP/HTTP to the collector, in either span source, and stamps tool spans with code locations |
| Reference agents | `adapters/adk/reference_agent` | Two deterministic, offline apps. `agent.py`: an LLM coordinator hands off to a `SequentialAgent` of a tool-using researcher and a writer. `workflow_app.py` (ADK 2): a graph `Workflow` that routes through a function node to an analyst using an MCP toolset, a remote A2A fact checker (`fact_checker.py`) and a reporter |
| Ingest | `crates/ariadne-trace-ingest` | Normalises both span sources into the same run graph |
| Static pass | `crates/ariadne-trace-static/src/adk.rs` | Finds apps, agents, sub-agents, hand-off targets, tools and models in source, plus ADK 2 workflows, MCP toolsets and A2A links |
| Forward graph | `crates/ariadne-trace-forward` | Matches ADK steps to that map and counts hand-offs, sub-agent calls, workflow routes, remote calls and tool calls |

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

`instrument()` takes the same arguments as the LangGraph adapter (`endpoint`, `agent_version`, `exporter`, `batch`) plus `mode`:

| `mode` | Span source | Notes |
| --- | --- | --- |
| `"openinference"` (default) | The OpenInference Google ADK instrumentor: `invocation [app]`, `agent_run [agent]`, `call_llm`, `execute_tool <tool>` | Every span carries `input.value` / `output.value`. Model and tool spans also carry `gen_ai.*` attributes |
| `"native"` | ADK's own OTel GenAI spans: `invoke_workflow <root agent>`, `invoke_agent <agent>`, `generate_content <model>`, `execute_tool <tool>` | Sets `OTEL_SEMCONV_STABILITY_OPT_IN=gen_ai_latest_experimental` and `OTEL_INSTRUMENTATION_GENAI_CAPTURE_MESSAGE_CONTENT=SPAN_ONLY` (unless already set) so messages, tool arguments and results land on the spans. Installs the provider globally, because ADK's tracer reads the global one |

If you already export ADK's native spans with your own OpenTelemetry setup, you need no adapter at all: point the OTLP exporter at the collector, turn on content capture as above, and set the resource attribute `ariadne.framework=google-adk`.

`@code_location` is optional for ADK. ADK registers every agent, model and tool by name, so the matcher links them by name; the code location adds file and line for tools and is the fallback when names are ambiguous.

Run the reference agent against a local collector:

```sh
cargo run -p ariadne-trace-collector &
cd adapters/adk
uv run python -m reference_agent.agent "What is 17% of the 2025 revenue?"            # OpenInference spans
uv run python -m reference_agent.agent --native "What is 17% of the 2025 revenue?"   # native ADK spans
uv run python -m reference_agent.workflow_app "What is 17% of the 2025 revenue?"     # ADK 2 workflow app
```

### Agent-to-agent (A2A) calls

ADK's A2A client and server do not pass the trace across the HTTP call. Left alone, a remote agent's spans start a new trace, and one request shows up as two unrelated runs.

`instrument()` fixes this for you. Call it in **both** processes, the one with the `RemoteA2aAgent` and the one serving the agent with `to_a2a`, and point both at the same collector:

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

Nothing else changes in your code. With `a2a=True` (the default), `instrument()` patches ADK's classes, so it works however and wherever your agents are built:

- every `RemoteA2aAgent` sends the W3C `traceparent` header, including on an `httpx_client` you pass in yourself;
- ADK's A2A executor (what `to_a2a` serves) continues the caller's trace while it runs the agent.

The served agent's workflow then appears under the caller's remote agent step, as one run:

```
agent    invoke_agent reviewer            (RemoteA2aAgent, caller process)
  workflow invoke_workflow reviewer_agent (served process)
    agent  invoke_agent reviewer_agent ...
```

The A2A SDK's own internal spans (request handler, event queue) are not agent steps, so the adapter does not export them. The agent card's host must match the URL the server advertises: use `localhost` on both sides, or the same IP.

**Without `instrument()`.** If you export ADK spans with your own OpenTelemetry setup, call `instrument_a2a()` once in each process instead; it does only the A2A part. For an A2A client or server that is not ADK's, two building blocks are exported as well:

| Helper | Side | Use |
| --- | --- | --- |
| `traced_httpx_client(**httpx_kwargs)` | caller | An `httpx.AsyncClient` that sends `traceparent`. Pass it to any client that takes one |
| `trace_context_middleware(asgi_app)` | server | Wraps any ASGI app so each request continues the caller's trace |

`adapters/adk/reference_agent/workflow_app.py` and `fact_checker.py` use only `instrument()`. To run the checker as its own server: `uv run python -m reference_agent.fact_checker [--native]`.

## What ingest reads

Both sources give the same step tree for the reference agent (`crates/ariadne-trace-ingest/tests/google_adk.rs`):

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

- Steps are typed from `gen_ai.operation.name` (`invoke_workflow`, `invoke_agent`, `generate_content`, `execute_tool`) or `openinference.span.kind`. When a span carries both, GenAI wins and inputs and outputs fall back to OpenInference's `input.value` / `output.value`.
- After `transfer_to_agent`, ADK runs the target agent next to the agent that handed off, not under it. The forward graph counts that as a hand-off (below).
- A run's input and final answer are read as plain text: from the root span when it has them (OpenInference's runner arguments and final event), otherwise from the first model call's user message and the last model call's answer (native spans, whose `invoke_workflow` span carries neither).
- ADK keeps a model span open while the tools it requested run. Tool calls are linked to the model call that requested them by tool-call id and start order, not end order.

### ADK 2: workflows, A2A and MCP

The workflow app (`workflow_app.py`, tests in `google_adk.rs` named `adk2_*`) adds three shapes:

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

- `invoke_node <name>` spans are `node` steps. ADK emits them in both modes; the OpenInference instrumentor does not wrap them.
- An OpenInference `invocation [...]` span is a workflow step even when it is not the trace root, so a served A2A agent's invocation is one.
- MCP tools run as ordinary `execute_tool` spans with `gen_ai.tool.type=McpTool`. The MCP client's own transport spans (`MCP send ...`) are not steps.

## What the static pass finds

`adk.rs` reads files that import from `google.adk`:

| Construct | Recognised from | Static node |
| --- | --- | --- |
| App | Root agent of `Runner(agent=...)`, `InMemoryRunner(...)`, `App(root_agent=...)`, or the module variable `root_agent` (what `adk run` / `adk web` load) | `graph:<root agent name>` |
| Agent | `Agent` / `LlmAgent`, `SequentialAgent`, `ParallelAgent`, `LoopAgent`, and user classes deriving from them or `BaseAgent`, called with a literal `name=`; assigned, nested inline, or built in a factory function | `agent:<name>` |
| Model | `model="gemini-..."`, `model=LiteLlm(model=...)` or any model object with a `model=` argument, or a variable holding one | `model:<name>` |
| Tool | Functions in `tools=[...]`, `FunctionTool(f)`, `LongRunningFunctionTool(f)`, `AgentTool(agent=x)`, tools imported from `google.adk.tools`, and ADK's `transfer_to_agent` for agents that can hand off | `tool:<name>` |
| Workflow (ADK 2) | `Workflow(name=..., edges=[...])` | `graph:<name>`, and a `node:<workflow>/<member>` per member |
| Workflow member | `START`, functions (`@node(name=...)` and `node(f, name=...)` rename them), agents, nested workflows | `node:<workflow>/<name>`, whose code unit is the `fn:`, `agent:` or `graph:` it runs |
| MCP tool | `McpToolset(...)` / `MCPToolset(...)` whose connection args name a server in the tree (a `.py` path or `-m module`), where the server is an `MCPServer(...)` / `FastMCP(...)` with `@server.tool()` functions. `tool_filter` and `tool_name_prefix` are applied | `tool:<prefix_name>`, framework `mcp`, code unit the server function |
| Remote agent | `RemoteA2aAgent(name=..., agent_card=URL)` | `agent:<name>` |
| A2A app | `to_a2a(agent, port=...)` (port literal or a variable; ADK's default is 8000) | `graph:<agent name>` |

Edges:

- `CALLS`: app to root agent; `SequentialAgent` / `ParallelAgent` / `LoopAgent` and custom agents to their sub-agents; agent to its model; `AgentTool` to the agent it wraps.
- `USES_TOOL`: agent, and its model, to each tool.
- `MAY_ROUTE_TO`: between workflow members, for each chain `(a, b, c)`, fan-out tuple `(a, (b, c))`, routing map `(a, {"route": b, ...})` and `Edge(from_node=..., to_node=...)`.
- `CALLS` (A2A): a remote agent to the `to_a2a` app in the tree served on its agent card's port, at reference confidence.
- `MAY_HANDOFF_TO`: LLM agent to the agents `transfer_to_agent` may pick, following ADK's rules: its sub-agents; and, when its parent is an LLM agent, the parent (unless `disallow_transfer_to_parent=True`) and its peers (unless `disallow_transfer_to_peers=True`).

## Measured on the reference agent

Three captured runs (revenue question in both span sources, headcount question in native spans), 37 steps, labels in `adapters/adk/reference_agent/match_labels.json`:

| Tiers enabled | Precision | Recall | Notes |
| --- | --- | --- | --- |
| All | 1.000 | 1.000 | 36 by registered name; the OpenInference root span (named after the app) by the agents under it |
| No registered names | 1.000 | 0.216 | Tools still match by name; agents and model calls need agent names |
| Code location only | 1.000 | 0.135 | Only tools carry a code location |

Every static edge is hit and there are no runtime-only nodes or edges: the hand-off `coordinator → research_pipeline`, the pipeline's calls to `researcher` and `writer`, each agent's model, and each model-to-tool call. The headcount run leaves `tool:calculator` unhit.

### ADK 2 workflow app

Three captured runs (revenue question in both span sources, an off-topic question in native spans that the router declines), 32 steps, labels in `adapters/adk/reference_agent/workflow_match_labels.json` (`crates/ariadne-trace-forward/tests/google_adk2.rs`): precision and recall 1.000 (31 by registered name, the OpenInference root by signature). Every route is counted (`classify → analyst` twice, `classify → decline` once), the remote call `fact_checker → graph:checker` is hit in both span sources, and each MCP tool call links to `find_passage` in `docs_server.py`. Workflow members that are agents match their `node:` id, so routes and agents line up. No runtime-only nodes or edges.

`scripts/e2e-adk.sh` runs the whole path live (collector, both span sources, SCIP, forward graph) and runs in CI.

## Limits and follow-ups

- Agents and workflows need a literal `name=`; names built at runtime leave them runtime-only. Workflow edges built in a loop or a helper function are not followed.
- MCP servers outside the source tree (a published package, `npx` servers, remote SSE / streamable HTTP servers) give no static tool nodes; their tool calls show as runtime-only. OpenAPI and other toolsets are not expanded.
- A remote agent is linked only to an A2A app in the same tree, by port. An agent served elsewhere is a leaf, but its spans still join the run when it uses `trace_context_middleware`.
- Static ids are names, so two apps in one tree that reuse an agent or tool name share a node.
- Hand-off targets that are reached at runtime but not declared (for example a peer added dynamically) show as runtime-only `MAY_HANDOFF_TO` edges.
- The ADK TypeScript and Java SDKs are not covered; the static pass is Python only.
