# Development

This document tells you how to build, test and change Ariadne Trace. Read [CONTRIBUTING.md](../CONTRIBUTING.md) first. It gives the license and the DCO sign-off that is necessary for each commit. To use Ariadne Trace on your own agent, refer to [get started](getting-started.md).

## Repository layout

The backend is a Rust workspace (`Cargo.toml` at the root). Python is only for agent-side adapters and reference agents.

| Path | Language | What it is | Depends on |
| --- | --- | --- | --- |
| `crates/ariadne-trace-model` | Rust | The graph model that all crates use: runs, steps, agents, tools, edge kinds, scores, verdicts, and the forward-graph types (`forward.rs`) | |
| `crates/ariadne-trace-ingest` | Rust | Decodes OTLP exports (protobuf and JSON). Classifies spans by convention (OTel GenAI, OpenInference). Makes one `RunGraph` for each trace. Example: `examples/dump.rs` | model |
| `crates/ariadne-trace-collector` | Rust | Axum HTTP server: `POST /v1/traces`, `GET /v1/runs`, `GET /v1/runs/{id}`. The storage is behind the `SpanStore` trait. `MemoryStore` is the only implementation at this time | model, ingest |
| `crates/ariadne-trace-static` | Rust | Static pass: tree-sitter Python parser (`python.rs`), SCIP resolution (`scip.rs`), LangGraph/LangChain recognizer (`langgraph.rs`). Binary `ariadne-trace-static` | model |
| `crates/ariadne-trace-forward` | Rust | Matches steps to static nodes (`matcher.rs`), calculates the coverage totals, and measures precision and recall (`metrics.rs`). Binary `ariadne-trace-forward` | model, ingest, static |
| `adapters/langgraph` | Python | `ariadne_trace_langgraph` adapter (`src/`), the scripted reference agent (`reference_agent/`) and its match labels, adapter tests (`tests/`), and `scripts/capture_fixture.py` | |
| `scripts/` | Bash | `e2e.sh` (end-to-end test) and `scip-index.sh` (SCIP index) | |
| `docs/` | Markdown | [Design spec](design-spec.md), [forward flow graph](forward-graph.md), [FAQ](FAQ.md) and these guides | |

The prerequisites are the same as in [get started](getting-started.md#prerequisites). You must also have the `rustfmt` and `clippy` components (`rustup component add rustfmt clippy`). Node.js is optional. With Node.js, the end-to-end test also does the SCIP resolution, as CI does.

## Build

```sh
cargo build --workspace
```

The code format obeys `rustfmt.toml` at the root.

## Run the checks

CI (`.github/workflows/ci.yml`) runs these same checks. All checks must pass before we merge a pull request:

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
(cd adapters/langgraph && uv run pytest -q)
scripts/e2e.sh
```

To run the tests of one crate, or one test:

```sh
cargo test -p ariadne-trace-forward
cargo test -p ariadne-trace-forward --test adversarial
cargo test -p ariadne-trace-ingest --test openinference_langgraph
```

### Where the tests are

| Tests | What they examine |
| --- | --- |
| `crates/ariadne-trace-ingest/tests/genai_semconv.rs` | Ingest of an export that uses the OTel GenAI semantic conventions (`fixtures/genai_semconv.json`) |
| `crates/ariadne-trace-ingest/tests/openinference_langgraph.rs` | Ingest of a real OpenInference export from the reference agent (`fixtures/openinference_langgraph.pb`) |
| `crates/ariadne-trace-collector/tests/http.rs` | The HTTP API: JSON, protobuf and gzip ingest, spans that arrive in different batches, rejected requests |
| `crates/ariadne-trace-forward/tests/reference_agent.rs` | Forward graph and precision/recall on the reference agent, with SCIP and without SCIP |
| `crates/ariadne-trace-forward/tests/adversarial.rs` | Difficult match cases: two graphs with the same default name, code locations that are out of date, dynamic tools |
| Unit tests in `src/` | Tests for each module, for example the static pass |
| `adapters/langgraph/tests/test_adapter.py` | The adapter, with an in-memory exporter |

## End-to-end test

```sh
scripts/e2e.sh
```

This test must have `cargo`, `uv`, `curl` and `python3`. It uses Node.js if Node.js is installed. The test does these steps:

1. It builds the collector and starts it on port `ARIADNE_E2E_PORT` (default 4399). Thus, it does not conflict with a collector that you run on 4318.
2. It runs the reference agent with the revenue question against the collector.
3. It gets the run graph and examines it. The graph must have 1 workflow step, 6 node steps, 4 model steps and 2 tool steps. It must also have tool call ids, code locations on tools, the final answer, and a complete span tree.
4. If `npx` is available, it makes an index of the reference agent with scip-python (`scripts/scip-index.sh`).
5. It makes the forward graph from the live run. The precision and the recall must be 1.0 on 16 labelled steps. The run must hit the expected constructs. There must be no runtime-only nodes.

The test writes its files to `$TMPDIR` (default `/tmp`): `ariadne-e2e-run.json`, `ariadne-e2e.scip` and `ariadne-e2e-forward.json`. When the test passes, its output ends with:

```
e2e ok: run <id>, 16 steps, 30 edges
forward ok: precision 1.0, recall 1.0, scip=True
```

`scip=False` tells you that the test did not find Node.js. In that condition, the forward graph used name-based resolution.

## Fixtures

The tests read real captured data. They do not use spans that a person wrote. When you change the reference agent or the adapter, make the fixtures again:

```sh
cd adapters/langgraph
# OpenInference export used by the ingest tests
PYTHONPATH=. uv run python scripts/capture_fixture.py ../../crates/ariadne-trace-ingest/tests/fixtures/openinference_langgraph.pb
# Second run (search only) used by the forward-graph tests
PYTHONPATH=. uv run python scripts/capture_fixture.py ../../crates/ariadne-trace-forward/tests/fixtures/headcount_run.pb \
  "What was the headcount at the end of 2025?"
cd ../..
# SCIP index used by the forward-graph tests
scripts/scip-index.sh adapters/langgraph crates/ariadne-trace-forward/tests/fixtures/reference_agent.scip
```

With `PYTHONPATH=.`, the script can import `reference_agent`. Without it, the script stops with `ModuleNotFoundError`. If a reference-agent step must match a different static node, also update `adapters/langgraph/reference_agent/match_labels.json`.

## Add to Ariadne Trace

- **A new framework.** Put the adapter in `adapters/<framework>` (agent side, any language). Put the static recognizer near `crates/ariadne-trace-static/src/langgraph.rs`. Refer to [framework adapters](design-spec.md#framework-adapters) in the spec.
- **A new span convention.** The classification code is in `crates/ariadne-trace-ingest/src/classify.rs`. The attribute keys are in `lib.rs` (`keys`). Add a captured fixture and a test near the other tests.
- **Persistent storage.** Implement `SpanStore` (`crates/ariadne-trace-collector/src/store.rs`).
- **Questions and answers.** Add them to the [FAQ](FAQ.md).

Keep the docs and the code in agreement. If you change a command, flag, route or environment variable, update [get started](getting-started.md) and the [reference](reference.md) in the same pull request.
