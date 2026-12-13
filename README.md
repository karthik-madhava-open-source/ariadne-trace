# Ariadne Trace

**Find the step that broke your agent.**

In the myth, Ariadne gave Theseus a thread so he could find his way back out of the labyrinth. Ariadne Trace does the same for AI agents and agent swarms: when a run ends in a wrong answer, it follows the thread back through every model call, tool call and hand-off to the step that caused it.

Every run becomes two graphs:

- **Forward flow graph**: a static code map (tree-sitter + SCIP) overlaid with runtime OpenTelemetry traces, so you see what *can* happen and what *did* happen, linked to file and line.
- **Reverse causal trace**: from any output, walk back along data-flow edges to every step that influenced it, score each step, and rank the likely root causes using an LLM judge, spectrum-based fault localisation, and counterfactual replay.

A record-and-replay harness stores every model/tool call in cassettes so a suspect step can be changed and the run replayed to test whether the outcome flips.

Ingest accepts OTel GenAI and OpenInference spans. Adapters exist for LangGraph and Google ADK, with CrewAI, Microsoft Agent Framework, Claude Agent SDK and OpenAI Agents SDK planned. Static analysis targets Python and TypeScript agents. The backend is written in **Rust**, and Ariadne Trace is self-hosted in your own Google Cloud project or a private environment.

## Name

The project is **Ariadne Trace**, called **Ariadne** for short. The package name is `ariadne-trace`. Nothing is published to a package registry yet.

## Status

Design: [docs/design-spec.md](docs/design-spec.md). Step 1 of 4 (core graph model and span ingest), step 2 (forward flow graph, see [docs/forward-graph.md](docs/forward-graph.md)) and step 3 (reverse trace and blame, see [docs/reverse-trace.md](docs/reverse-trace.md)) are done. Google ADK, including ADK 2 workflows, A2A calls and MCP toolsets, has adapter, ingest and static-pass support (see [docs/google-adk.md](docs/google-adk.md)). Step 4 (record and replay) follows.

## Documentation

- [Getting started](docs/getting-started.md): build Ariadne Trace, run the collector, instrument a LangGraph agent and produce its forward flow graph.
- [Reference](docs/reference.md): command-line tools, collector HTTP API, environment variables (`ARIADNE_*`) and span attributes.
- [Development](docs/development.md): repository layout, tests, the end-to-end script and fixtures, for contributors.
- [Forward flow graph](docs/forward-graph.md), [reverse trace and blame](docs/reverse-trace.md), [blame benchmarks](docs/benchmarks.md), [design spec](docs/design-spec.md) and [FAQ](docs/FAQ.md).

## Layout

| Path | What it is |
| --- | --- |
| `crates/ariadne-trace-model` | Graph model: runs, steps, agents, tools, scores, verdicts, edge kinds |
| `crates/ariadne-trace-ingest` | Decodes OTLP exports and normalises OTel GenAI and OpenInference spans into a run graph |
| `crates/ariadne-trace-collector` | OTLP/HTTP receiver (`POST /v1/traces`) and run-graph API (`GET /v1/runs/{id}`) |
| `crates/ariadne-trace-static` | Static pass: tree-sitter parse of Python, SCIP call resolution, LangGraph/LangChain recogniser (graphs, nodes, routers, tools, models), Google ADK recogniser (apps, agents, sub-agents, hand-offs, tools, models, ADK 2 workflows, MCP toolsets, A2A agents) |
| `crates/ariadne-trace-forward` | Merges the static map with runs: step-to-code matching, hit counts, unhit paths, runtime-only nodes, match precision/recall |
| `crates/ariadne-trace-reverse` | Reverse trace: data-flow (`FEEDS`) edges, causal path from an output, per-step rule scores and roll-ups, edge precision/recall |
| `crates/ariadne-trace-blame` | Blame: LLM judge (Claude or OpenAI-compatible), spectrum-based fault localisation, ranked verdicts; TraceElephant and Who&When benchmark CLI |
| `adapters/langgraph` | Python adapter for LangGraph plus a deterministic reference agent with fault injection (`ARIADNE_FAULT`) |
| `adapters/adk` | Python adapter for Google ADK (OpenInference or native ADK spans, A2A trace propagation) plus two deterministic reference apps, one of them an ADK 2 workflow with MCP and A2A |
| `scripts/e2e.sh` | Starts the collector, runs the LangGraph reference agent, checks the run graph and the forward graph |
| `scripts/e2e-adk.sh` | The same for the ADK reference apps, in both span sources |
| `scripts/scip-index.sh` | Generates a SCIP index for a Python agent with scip-python |

## Quick start

The full walkthrough, with prerequisites, is in [getting started](docs/getting-started.md).

```sh
cargo run -p ariadne-trace-collector            # listens on 127.0.0.1:4318, the standard OTLP/HTTP port
cd adapters/langgraph
uv run python -m reference_agent.agent "What is 17% of the 2025 revenue?"
curl -s localhost:4318/v1/runs        # then GET /v1/runs/<id> for the graph
```

Forward graph for the reference agent (static map + runs, with match precision/recall):

```sh
scripts/scip-index.sh adapters/langgraph /tmp/ref.scip     # optional; needs Node.js
cargo run -p ariadne-trace-forward -- --src adapters/langgraph --scip /tmp/ref.scip \
  --run crates/ariadne-trace-ingest/tests/fixtures/openinference_langgraph.pb \
  --labels adapters/langgraph/reference_agent/match_labels.json --tiers > forward.json
```

Reverse trace and blame for a fault-injection suite (the injected bad retrieval ranks first):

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

Instrument a Google ADK agent (details in [docs/google-adk.md](docs/google-adk.md)):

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

Contributions are welcome. See [CONTRIBUTING.md](CONTRIBUTING.md): every commit needs a DCO sign-off (`git commit -s`). Please follow the [code of conduct](CODE_OF_CONDUCT.md), and report security problems privately as described in [SECURITY.md](SECURITY.md).

## License

Ariadne Trace is licensed under the [Apache License 2.0](LICENSE). Contributions are accepted under the same license.
