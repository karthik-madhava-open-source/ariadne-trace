# Ariadne Trace

**Find the step that broke your agent.**

In the Greek myth, Ariadne gave Theseus a thread. The thread showed him the way out of the labyrinth. Ariadne Trace does the same for AI agents and agent swarms. When a run ends with an incorrect answer, Ariadne Trace follows the thread back through each model call, tool call and hand-off. It finds the step that caused the incorrect answer.

Ariadne Trace changes each run into two graphs:

- **Forward flow graph**: This graph puts runtime OpenTelemetry traces on top of a static code map (tree-sitter + SCIP). It shows what *can* occur and what *did* occur. Each part has a link to its file and line.
- **Reverse causal trace**: This graph starts at an output and goes back along the data-flow edges. It finds each step that had an effect on the output and gives a score to each step. Then it ranks the possible root causes. It uses an LLM judge, spectrum-based fault localization and counterfactual replay.

A record-and-replay harness keeps each model call and tool call in cassettes. You can change a suspect step and replay the run. The replay shows if the outcome flips.

Ingest accepts OTel GenAI spans and OpenInference spans. There are adapters for LangGraph and Google ADK. Adapters for CrewAI, Microsoft Agent Framework, Claude Agent SDK and OpenAI Agents SDK are planned. The static analysis is for Python and TypeScript agents. The backend is in **Rust**. You host Ariadne Trace in your own Google Cloud project or in a private environment.

## Name

The name of the project is **Ariadne Trace**. The short name is **Ariadne**. The package name is `ariadne-trace`. No package is in a package registry at this time.

## Status

The design is in [docs/design-spec.md](docs/design-spec.md). The build plan has 4 steps:

- Step 1 (core graph model and span ingest) is complete.
- Step 2 (forward flow graph) is complete. Refer to [docs/forward-graph.md](docs/forward-graph.md).
- Step 3 (reverse trace and blame) is complete. Refer to [docs/reverse-trace.md](docs/reverse-trace.md).
- Step 4 (record and replay) is next.

Google ADK has support in the adapter, in ingest and in the static pass. This includes ADK 2 workflows, A2A calls and MCP toolsets. Refer to [docs/google-adk.md](docs/google-adk.md).

## Documentation

- [Get started](docs/getting-started.md): Build Ariadne Trace, run the collector, instrument a LangGraph agent and make its forward flow graph.
- [Reference](docs/reference.md): Command-line tools, collector HTTP API, environment variables (`ARIADNE_*`) and span attributes.
- [Development](docs/development.md): Repository layout, tests, end-to-end script and fixtures. This document is for contributors.
- [Forward flow graph](docs/forward-graph.md), [reverse trace and blame](docs/reverse-trace.md), [blame benchmarks](docs/benchmarks.md), [design spec](docs/design-spec.md) and [FAQ](docs/FAQ.md).

## Layout

| Path | What it is |
| --- | --- |
| `crates/ariadne-trace-model` | Graph model: runs, steps, agents, tools, scores, verdicts and edge kinds |
| `crates/ariadne-trace-ingest` | Decodes OTLP exports. Normalizes OTel GenAI and OpenInference spans into a run graph |
| `crates/ariadne-trace-collector` | OTLP/HTTP receiver (`POST /v1/traces`) and run-graph API (`GET /v1/runs/{id}`) |
| `crates/ariadne-trace-static` | Static pass: tree-sitter parse of Python and SCIP call resolution. The LangGraph/LangChain recognizer finds graphs, nodes, routers, tools and models. The Google ADK recognizer finds apps, agents, sub-agents, hand-offs, tools, models, ADK 2 workflows, MCP toolsets and A2A agents |
| `crates/ariadne-trace-forward` | Merges the static map with runs: step-to-code match, hit counts, unhit paths, runtime-only nodes, match precision and recall |
| `crates/ariadne-trace-reverse` | Reverse trace: data-flow (`FEEDS`) edges, causal path from an output, rule scores and roll-ups for each step, edge precision and recall |
| `crates/ariadne-trace-blame` | Blame: LLM judge (Claude or OpenAI-compatible), spectrum-based fault localization and ranked verdicts. It also has the CLI for the TraceElephant and Who&When benchmarks |
| `adapters/langgraph` | Python adapter for LangGraph. It also has a deterministic reference agent with fault injection (`ARIADNE_FAULT`) |
| `adapters/adk` | Python adapter for Google ADK (OpenInference or native ADK spans, A2A trace propagation). It also has two deterministic reference apps. One app is an ADK 2 workflow with MCP and A2A |
| `scripts/e2e.sh` | Starts the collector, runs the LangGraph reference agent, and does a check of the run graph and the forward graph |
| `scripts/e2e-adk.sh` | Does the same for the ADK reference apps, with the two span sources |
| `scripts/scip-index.sh` | Makes a SCIP index for a Python agent with scip-python |

## Quick start

For the full procedure and the prerequisites, refer to [get started](docs/getting-started.md).

```sh
cargo run -p ariadne-trace-collector            # listens on 127.0.0.1:4318, the standard OTLP/HTTP port
cd adapters/langgraph
uv run python -m reference_agent.agent "What is 17% of the 2025 revenue?"
curl -s localhost:4318/v1/runs        # then GET /v1/runs/<id> for the graph
```

Make the forward graph for the reference agent. The graph contains the static map, the runs, and the match precision and recall:

```sh
scripts/scip-index.sh adapters/langgraph /tmp/ref.scip     # optional; needs Node.js
cargo run -p ariadne-trace-forward -- --src adapters/langgraph --scip /tmp/ref.scip \
  --run crates/ariadne-trace-ingest/tests/fixtures/openinference_langgraph.pb \
  --labels adapters/langgraph/reference_agent/match_labels.json --tiers > forward.json
```

Do the reverse trace and blame for a fault-injection suite. The injected bad retrieval gets rank 1:

```sh
cargo run -p ariadne-trace-blame -- runs --run crates/ariadne-trace-blame/tests/fixtures/suite_wrong_doc.pb --expect 714000
```

Instrument your own LangGraph agent:

```python
from ariadne_trace_langgraph import instrument, code_location

provider = instrument(service_name="my-agent")   # exports to ARIADNE_COLLECTOR_ENDPOINT

@code_location          # stamps the node's span with file, function and line
def planner(state): ...

provider.shutdown()     # flush before exit
```

Instrument a Google ADK agent. For more data, refer to [docs/google-adk.md](docs/google-adk.md):

```python
from ariadne_trace_adk import instrument, code_location

provider = instrument(service_name="my-agent")   # or mode="native" for ADK's own GenAI spans

@code_location          # optional: stamps the tool's span with file, function and line
def search_docs(query: str) -> str: ...

provider.shutdown()
```

## Tests

```sh
cargo test --workspace
(cd adapters/langgraph && uv run pytest -q)
(cd adapters/adk && uv run pytest -q)
scripts/e2e.sh
scripts/e2e-adk.sh
```

## Contributing

You can contribute to this project. Refer to [CONTRIBUTING.md](CONTRIBUTING.md). Each commit must have a DCO sign-off (`git commit -s`). Obey the [code of conduct](CODE_OF_CONDUCT.md). Report security problems privately, as [SECURITY.md](SECURITY.md) tells you.

## License

The license of Ariadne Trace is the [Apache License 2.0](LICENSE). The same license applies to all contributions.
