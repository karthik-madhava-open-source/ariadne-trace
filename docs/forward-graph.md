# Forward flow graph (step 2)

The forward graph is the static code map with runs on top of it. Static analysis shows what *can* occur. Runs show what *did* occur. Each node and each edge contains the two types of data.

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
| Resolve | `ariadne-trace-static::scip` | Reads a scip-python index: the symbol at a position, and the definition of a symbol. Calls that SCIP resolves get confidence 1.0. SCIP is the authority where it has an occurrence. A symbol from a dependency shows that the call goes out of the tree. Without SCIP, calls resolve by name in the file and through imports, with confidence 0.5 |
| Recognize | `ariadne-trace-static::langgraph`, `::adk` | LangGraph: `StateGraph` + `add_node` / `add_edge` / `add_conditional_edges` / `set_entry_point`, `ToolNode([...])`, `@tool`, `StructuredTool.from_function`. Also chat-model constructors through `.bind_tools(...)`, which includes classes that derive from `BaseChatModel`. Google ADK: apps, agents, sub-agents, hand-off targets, tools and models, ADK 2 `Workflow` graphs, MCP toolsets and A2A remote agents ([google-adk.md](google-adk.md)) |
| Match | `ariadne-trace-forward::matcher` | Connects a step to a static node (`INSTANCE_OF`), in the sequence that the spec gives: registered name, then adapter code location, then signature |
| Aggregate | `ariadne-trace-forward` | Hit counts, runs and latency for each node. Traversal counts and gaps for each edge. Unhit constructs. Runtime-only nodes and edges |
| Score | `ariadne-trace-forward::metrics` | Precision and recall against hand labels, for each step kind and for each tier |

All stages are in Rust. The only tool that is not in Rust is scip-python, which is the indexer that the spec gives. `scripts/scip-index.sh` runs it, and Rust code reads its output.

## Static node ids

| Kind | Id | Example |
| --- | --- | --- |
| Module / function / class | `module:<file>`, `fn:<file>:<qualname>`, `class:<file>:<qualname>` | `fn:reference_agent/agent.py:planner` |
| Graph | `graph:<key>`. The key is the function that contains the graph, or `<module>.<var>` at module level | `graph:build_graph` |
| Graph node | `node:<key>/<name>` (also `__start__` / `__end__` when the code refers to them) | `node:build_graph/tools` |
| Router | `router:<key>/<function>` | `router:build_graph/route_after_planner` |
| Tool | `tool:<registered name>` | `tool:search_docs` |
| Model client | `model:<model name>` | `model:scripted-planner` |
| Agent (ADK) | `agent:<registered name>` | `agent:researcher` |
| App (ADK) | `graph:<root agent name>` | `graph:coordinator` |
| Workflow (ADK 2) | `graph:<workflow name>`, members `node:<workflow>/<name>` | `node:research_workflow/classify` |
| MCP tool | `tool:<registered name>`, framework `mcp`. The code unit is the server function | `tool:find_passage` |

Each construct has a `code_unit`, which is the function that implements it. Thus, a hit on `node:build_graph/planner` is also a hit on `fn:...:planner`. Parent steps and child steps connect through the code unit. For example, graph node `planner` gets to `model:scripted-planner` through `fn planner CALLS model`.

## Match tiers

1. **Registered name** (confidence 1.0). This tier matches these names:
   - The workflow name (`gen_ai.workflow.name`, or the span name) to the graph name. More than one graph can have the default LangGraph name `LangGraph`. Then the matcher uses the graph that contains all the node names of the run.
   - The node name in the matched graph.
   - The tool name, the model name and the agent name.
2. **Code location** (0.9 for a construct, 0.8 for a function without a construct). `code.file.path` + `code.line.number` find the innermost function. The stamped function name must agree. Thus, a line number that is out of date does not connect to an adjacent function.
3. **Signature** (0.6). This tier compares the normalized name with the static names of compatible kinds. For a model call, it uses the one model that the function of the parent step refers to in the static call graph. For a workflow step, it uses the one graph that calls the agents below it.

Steps without a match become runtime-only nodes `runtime:<kind>:<name>`.

The matcher counts these edges at runtime:

- **Graph-node transitions** below each workflow step, on `MAY_ROUTE_TO`. This includes the entry and the exit.
- **The decision of a router step**, on `router -> next node`.
- **Parent and child steps**, on the `CALLS` / `USES_TOOL` edge that connects their static nodes.
- **Model to tool**, by tool-call id, on `model USES_TOOL tool`. The call id of the tool step is in the output of a model step that started before it.
- **An agent step after a `transfer_to_agent` call** of a sibling agent, on `MAY_HANDOFF_TO`.

If a transition has no static edge, the graph keeps it as a runtime-only edge.

## Measured on the reference agent

The data is from two captured runs with 27 steps. The revenue question uses search and then the calculator. The headcount question uses only search. The labels are in `adapters/langgraph/reference_agent/match_labels.json`. To get the same results, use `cargo run -p ariadne-trace-forward -- ... --tiers` or `cargo test -p ariadne-trace-forward`.

| Tiers in use | Precision | Recall | Notes |
| --- | --- | --- | --- |
| All | 1.000 | 1.000 | 22 by registered name, 5 routers by code location |
| No registered names | 1.000 | 1.000 | Code location + signature find all the matches |
| Code location only | 1.000 | 0.556 | Model calls, the `ToolNode` node and the workflow have no code location |
| Signature only | 1.000 | 1.000 | The names in this agent are not ambiguous |

The reference agent is small and is not ambiguous. Thus, these numbers primarily show that each tier operates. The adversarial tests (`crates/ariadne-trace-forward/tests/adversarial.rs`) examine the more difficult conditions:

- Two graphs with the same default name and a shared node name
- A code location that is out of date
- A dynamic tool that must stay runtime-only

The next useful benchmark is a larger labelled agent with more than one agent and with handoffs.

## Limits and follow-ups

- The static pass is only for Python. The TypeScript static pass (scip-typescript, tree-sitter-typescript) is Phase 3 in the spec.
- There are recognizers for LangGraph/LangChain and Google ADK. [google-adk.md](google-adk.md) gives the ADK measurements. You can add recognizers for CrewAI, Agent Framework, Claude Agent SDK and OpenAI Agents SDK near `langgraph.rs` and `adk.rs`.
- The static pass does not follow graphs that helpers build. Examples are `add_sequence`, subgraphs that are nodes, and nodes that a loop adds.
- The forward graph is a library and a CLI (`ariadne-trace-forward`). To serve it from the collector (`GET /v1/forward`), the static graph must be in storage with the runs. The Postgres storage PR is the correct place for this.
- When the reference agent changes, make the SCIP fixture (`crates/ariadne-trace-forward/tests/fixtures/reference_agent.scip`) again with `scripts/scip-index.sh`. The e2e test makes the index again in each run.
