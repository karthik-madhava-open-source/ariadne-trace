# Forward flow graph (step 2)

The forward graph is the static code map with runs laid over it. Static analysis says what *can* happen, runs say what *did* happen, and each node and edge carries both.

## Pipeline

```
source tree ──tree-sitter──▶ syntax facts ──┐
                                            ├─▶ recognisers ─▶ StaticGraph ─┐
scip-python ──▶ SCIP index ─▶ resolution ───┘                               ├─▶ matcher ─▶ ForwardGraph
OTLP spans ──▶ ariadne-trace-ingest ─▶ RunGraph(s) ────────────────────────────────────┘          └─▶ precision / recall
```

| Stage | Crate | What it does |
| --- | --- | --- |
| Parse | `ariadne-trace-static::python` | tree-sitter Python: functions, classes (with decorators and bases), call sites, assignments, `from x import y`, identifier references, router `return "..."` literals |
| Resolve | `ariadne-trace-static::scip` | Reads a scip-python index: symbol at a position, symbol to definition. Calls SCIP resolves get confidence 1.0; SCIP is authoritative where it has an occurrence (a symbol from a dependency means the call leaves the tree). Without SCIP, calls resolve by name in the file and through imports at 0.5 |
| Recognise | `ariadne-trace-static::langgraph`, `::adk` | LangGraph: `StateGraph` + `add_node` / `add_edge` / `add_conditional_edges` / `set_entry_point`, `ToolNode([...])`, `@tool`, `StructuredTool.from_function`, chat-model constructors (incl. classes deriving `BaseChatModel`) through `.bind_tools(...)`. Google ADK: apps, agents, sub-agents, hand-off targets, tools and models, ADK 2 `Workflow` graphs, MCP toolsets and A2A remote agents ([google-adk.md](google-adk.md)) |
| Match | `ariadne-trace-forward::matcher` | Step to static node (`INSTANCE_OF`), in the spec's order: registered name, then adapter code location, then signature |
| Aggregate | `ariadne-trace-forward` | Hit counts, runs and latency per node; traversal counts and gaps per edge; unhit constructs; runtime-only nodes and edges |
| Score | `ariadne-trace-forward::metrics` | Precision and recall against hand labels, per step kind, per tier |

All of it is Rust. The only non-Rust tool is scip-python itself (run through `scripts/scip-index.sh`), which is the indexer the spec names; its output is read in Rust.

## Static node ids

| Kind | Id | Example |
| --- | --- | --- |
| Module / function / class | `module:<file>`, `fn:<file>:<qualname>`, `class:<file>:<qualname>` | `fn:reference_agent/agent.py:planner` |
| Graph | `graph:<key>`, key = enclosing function, or `<module>.<var>` at module level | `graph:build_graph` |
| Graph node | `node:<key>/<name>` (plus `__start__` / `__end__` when referenced) | `node:build_graph/tools` |
| Router | `router:<key>/<function>` | `router:build_graph/route_after_planner` |
| Tool | `tool:<registered name>` | `tool:search_docs` |
| Model client | `model:<model name>` | `model:scripted-planner` |
| Agent (ADK) | `agent:<registered name>` | `agent:researcher` |
| App (ADK) | `graph:<root agent name>` | `graph:coordinator` |
| Workflow (ADK 2) | `graph:<workflow name>`, members `node:<workflow>/<name>` | `node:research_workflow/classify` |
| MCP tool | `tool:<registered name>`, framework `mcp`, code unit the server function | `tool:find_passage` |

Constructs carry `code_unit`, the function that implements them, so a hit on `node:build_graph/planner` also counts on `fn:...:planner`, and parent/child steps link through it (graph node `planner` reaches `model:scripted-planner` via `fn planner CALLS model`).

## Matching tiers

1. **Registered name** (confidence 1.0): workflow name (`gen_ai.workflow.name`, or the span name) to graph name (several graphs with LangGraph's default name `LangGraph` are told apart by which one has all the run's node names), node name within the matched graph, tool name, model name, agent name.
2. **Code location** (0.9 for a construct, 0.8 for a bare function): `code.file.path` + `code.line.number` pick the innermost function, and the stamped function name must agree, so a stale line number does not link to a neighbour.
3. **Signature** (0.6): normalised name against static names of compatible kinds; for model calls, the one model the parent step's function references in the static call graph; for a workflow step, the one graph that calls the agents under it.

Unmatched steps become runtime-only nodes `runtime:<kind>:<name>`.

Edges counted at runtime: graph-node transitions under each workflow step (including entry and exit) on `MAY_ROUTE_TO`; a router step's decision on `router -> next node`; parent/child steps on the `CALLS` / `USES_TOOL` edge linking their static nodes; model-to-tool by tool-call id (the tool step's call id in the output of a model step that started earlier) on `model USES_TOOL tool`; and an agent step that follows a sibling agent's `transfer_to_agent` call on `MAY_HANDOFF_TO`. Transitions with no static edge are kept as runtime-only edges.

## Measured on the reference agent

Two captured runs (revenue question: search then calculator; headcount question: search only), 27 steps, labels in `adapters/langgraph/reference_agent/match_labels.json`. Reproduce with `cargo run -p ariadne-trace-forward -- ... --tiers` or `cargo test -p ariadne-trace-forward`.

| Tiers enabled | Precision | Recall | Notes |
| --- | --- | --- | --- |
| All | 1.000 | 1.000 | 22 by registered name, 5 routers by code location |
| No registered names | 1.000 | 1.000 | Code location + signature recover everything |
| Code location only | 1.000 | 0.556 | Model calls, the `ToolNode` node and the workflow carry no code location |
| Signature only | 1.000 | 1.000 | Names in this agent are unambiguous |

The reference agent is small and unambiguous, so these numbers mostly show that each tier works. The adversarial tests (`crates/ariadne-trace-forward/tests/adversarial.rs`) cover what it does not: two graphs with the same default name and a shared node name, a stale code location, and a dynamic tool that must stay runtime-only. A larger labelled agent (multi-agent, handoffs) is the next benchmark worth adding.

## Limits and follow-ups

- Python only; the TypeScript static pass (scip-typescript, tree-sitter-typescript) is Phase 3 in the spec.
- Recognisers cover LangGraph/LangChain and Google ADK ([google-adk.md](google-adk.md) has the ADK measurements). CrewAI, Agent Framework, Claude Agent SDK and OpenAI Agents SDK recognisers plug in beside `langgraph.rs` and `adk.rs`.
- Graph building through helpers (`add_sequence`, subgraphs added as nodes, nodes added in loops) is not followed yet.
- The forward graph is a library and CLI (`ariadne-trace-forward`). Serving it from the collector (`GET /v1/forward`) needs the static graph stored next to runs, which fits the Postgres storage PR.
- The SCIP fixture (`crates/ariadne-trace-forward/tests/fixtures/reference_agent.scip`) must be regenerated with `scripts/scip-index.sh` when the reference agent changes; e2e regenerates it on every run.
