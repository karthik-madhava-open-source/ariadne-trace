# Google ADK support

Ariadne Trace reads runs of agents built with Google's [Agent Development Kit](https://google.github.io/adk-docs/) (ADK, Python) and maps them onto their source code, the same way it does for LangGraph. Tested with `google-adk` 2.16 and `openinference-instrumentation-google-adk` 1.1.

| Part | Where | What it does |
| --- | --- | --- |
| Adapter | `adapters/adk` (`ariadne_trace_adk`) | Exports ADK spans over OTLP/HTTP to the collector, in either span source, and stamps tool spans with code locations |
| Reference agent | `adapters/adk/reference_agent` | A deterministic, offline ADK agent: an LLM coordinator hands off to a `SequentialAgent` of a tool-using researcher and a writer |
| Ingest | `crates/ariadne-trace-ingest` | Normalises both span sources into the same run graph |
| Static pass | `crates/ariadne-trace-static/src/adk.rs` | Finds apps, agents, sub-agents, hand-off targets, tools and models in source |
| Forward graph | `crates/ariadne-trace-forward` | Matches ADK steps to that map and counts hand-offs, sub-agent calls and tool calls |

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
```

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

## What the static pass finds

`adk.rs` reads files that import from `google.adk`:

| Construct | Recognised from | Static node |
| --- | --- | --- |
| App | Root agent of `Runner(agent=...)`, `InMemoryRunner(...)`, `App(root_agent=...)`, or the module variable `root_agent` (what `adk run` / `adk web` load) | `graph:<root agent name>` |
| Agent | `Agent` / `LlmAgent`, `SequentialAgent`, `ParallelAgent`, `LoopAgent`, and user classes deriving from them or `BaseAgent`, called with a literal `name=`; assigned, nested inline, or built in a factory function | `agent:<name>` |
| Model | `model="gemini-..."`, `model=LiteLlm(model=...)` or any model object with a `model=` argument, or a variable holding one | `model:<name>` |
| Tool | Functions in `tools=[...]`, `FunctionTool(f)`, `LongRunningFunctionTool(f)`, `AgentTool(agent=x)`, tools imported from `google.adk.tools`, and ADK's `transfer_to_agent` for agents that can hand off | `tool:<name>` |

Edges:

- `CALLS`: app to root agent; `SequentialAgent` / `ParallelAgent` / `LoopAgent` and custom agents to their sub-agents; agent to its model; `AgentTool` to the agent it wraps.
- `USES_TOOL`: agent, and its model, to each tool.
- `MAY_HANDOFF_TO`: LLM agent to the agents `transfer_to_agent` may pick, following ADK's rules: its sub-agents; and, when its parent is an LLM agent, the parent (unless `disallow_transfer_to_parent=True`) and its peers (unless `disallow_transfer_to_peers=True`).

## Measured on the reference agent

Three captured runs (revenue question in both span sources, headcount question in native spans), 37 steps, labels in `adapters/adk/reference_agent/match_labels.json`:

| Tiers enabled | Precision | Recall | Notes |
| --- | --- | --- | --- |
| All | 1.000 | 1.000 | 36 by registered name; the OpenInference root span (named after the app) by the agents under it |
| No registered names | 1.000 | 0.216 | Tools still match by name; agents and model calls need agent names |
| Code location only | 1.000 | 0.135 | Only tools carry a code location |

Every static edge is hit and there are no runtime-only nodes or edges: the hand-off `coordinator → research_pipeline`, the pipeline's calls to `researcher` and `writer`, each agent's model, and each model-to-tool call. The headcount run leaves `tool:calculator` unhit.

`scripts/e2e-adk.sh` runs the whole path live (collector, both span sources, SCIP, forward graph) and runs in CI.

## Limits and follow-ups

- ADK 2's graph `Workflow` API (`google.adk.workflow`) is not recognised yet. ADK now marks `SequentialAgent` as deprecated in its favour, though a `Workflow` cannot yet be an LLM agent's sub-agent, so the reference agent still uses `SequentialAgent`.
- Agents need a literal `name=`; names built at runtime leave the agent runtime-only. Toolsets (`McpToolset`, OpenAPI toolsets) and A2A remote agents are not expanded.
- Hand-off targets that are reached at runtime but not declared (for example a peer added dynamically) show as runtime-only `MAY_HANDOFF_TO` edges.
- The ADK TypeScript and Java SDKs are not covered; the static pass is Python only.
