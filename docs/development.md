# Development

How to build, test and change Ariadne Trace itself. Read [CONTRIBUTING.md](../CONTRIBUTING.md) first for the license and the DCO sign-off every commit needs. To use Ariadne Trace on your own agent, see [getting started](getting-started.md).

## Repository layout

The backend is a Rust workspace (`Cargo.toml` at the root). Python is used only for agent-side adapters and reference agents.

| Path | Language | What it is | Depends on |
| --- | --- | --- | --- |
| `crates/ariadne-trace-model` | Rust | The graph model shared by everything: runs, steps, agents, tools, edge kinds, scores, verdicts, and the forward-graph types (`forward.rs`) | |
| `crates/ariadne-trace-ingest` | Rust | Decodes OTLP exports (protobuf and JSON), classifies spans by convention (OTel GenAI, OpenInference) and builds a `RunGraph` per trace. Example: `examples/dump.rs` | model |
| `crates/ariadne-trace-collector` | Rust | Axum HTTP server: `POST /v1/traces`, `GET /v1/runs`, `GET /v1/runs/{id}`. Storage sits behind the `SpanStore` trait; `MemoryStore` is the only implementation today | model, ingest |
| `crates/ariadne-trace-static` | Rust | Static pass: tree-sitter Python parsing (`python.rs`), SCIP resolution (`scip.rs`), the LangGraph/LangChain recogniser (`langgraph.rs`). Binary `ariadne-trace-static` | model |
| `crates/ariadne-trace-forward` | Rust | Matches steps to static nodes (`matcher.rs`), aggregates coverage, scores precision and recall (`metrics.rs`). Binary `ariadne-trace-forward` | model, ingest, static |
| `adapters/langgraph` | Python | `ariadne_trace_langgraph` adapter (`src/`), the scripted reference agent (`reference_agent/`), its match labels, adapter tests (`tests/`), and `scripts/capture_fixture.py` | |
| `scripts/` | Bash | `e2e.sh` (end-to-end test) and `scip-index.sh` (SCIP indexing) | |
| `docs/` | Markdown | [Design spec](design-spec.md), [forward flow graph](forward-graph.md), [FAQ](FAQ.md), these guides | |

Prerequisites are the same as in [getting started](getting-started.md#prerequisites), plus the `rustfmt` and `clippy` components (`rustup component add rustfmt clippy`). Node.js is optional but lets the end-to-end test exercise SCIP resolution, as CI does.

## Build

```sh
cargo build --workspace
```

Formatting follows `rustfmt.toml` at the root.

## Run the checks

CI (`.github/workflows/ci.yml`) runs exactly these, and a pull request needs all of them to pass:

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
(cd adapters/langgraph && uv run pytest -q)
scripts/e2e.sh
```

To run one crate's tests, or one test:

```sh
cargo test -p ariadne-trace-forward
cargo test -p ariadne-trace-forward --test adversarial
cargo test -p ariadne-trace-ingest --test openinference_langgraph
```

### Where the tests are

| Tests | What they cover |
| --- | --- |
| `crates/ariadne-trace-ingest/tests/genai_semconv.rs` | Ingest of an OTel GenAI semantic-conventions export (`fixtures/genai_semconv.json`) |
| `crates/ariadne-trace-ingest/tests/openinference_langgraph.rs` | Ingest of a real OpenInference export captured from the reference agent (`fixtures/openinference_langgraph.pb`) |
| `crates/ariadne-trace-collector/tests/http.rs` | The HTTP API: JSON, protobuf and gzip ingest, spans split across batches, rejected requests |
| `crates/ariadne-trace-forward/tests/reference_agent.rs` | Forward graph and precision/recall on the reference agent, with and without SCIP |
| `crates/ariadne-trace-forward/tests/adversarial.rs` | Hard matching cases: two graphs with the same default name, stale code locations, dynamic tools |
| Unit tests in `src/` | Per-module tests, for example the static pass |
| `adapters/langgraph/tests/test_adapter.py` | The adapter, against an in-memory exporter |

## End-to-end test

```sh
scripts/e2e.sh
```

It needs `cargo`, `uv`, `curl` and `python3`, and uses Node.js when it is installed. It:

1. Builds the collector and starts it on port `ARIADNE_E2E_PORT` (default 4399), so it does not clash with a collector you already run on 4318.
2. Runs the reference agent with the revenue question against it.
3. Fetches the run graph and checks it: 1 workflow, 6 node, 4 model and 2 tool steps, tool call ids, code locations on tools, the final answer, and a complete span tree.
4. If `npx` is available, indexes the reference agent with scip-python (`scripts/scip-index.sh`).
5. Builds the forward graph from the live run and checks precision and recall of 1.0 on 16 labelled steps, the expected constructs hit, and no runtime-only nodes.

It writes its files to `$TMPDIR` (default `/tmp`): `ariadne-e2e-run.json`, `ariadne-e2e.scip` and `ariadne-e2e-forward.json`. A passing run ends with:

```
e2e ok: run <id>, 16 steps, 30 edges
forward ok: precision 1.0, recall 1.0, scip=True
```

`scip=False` means Node.js was not found and the forward graph used name-based resolution.

## Fixtures

Tests read real captured data, not hand-written spans. Regenerate the fixtures when you change the reference agent or the adapter:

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

`PYTHONPATH=.` lets the script import `reference_agent`; without it the script fails with `ModuleNotFoundError`. If you change which static node a reference-agent step should match, update `adapters/langgraph/reference_agent/match_labels.json` too.

## Adding to Ariadne Trace

- **Another framework.** An adapter goes under `adapters/<framework>` (agent side, any language), and a static recogniser goes beside `crates/ariadne-trace-static/src/langgraph.rs`. See [framework adapters](design-spec.md#framework-adapters) in the spec.
- **Another span convention.** Classification lives in `crates/ariadne-trace-ingest/src/classify.rs`, attribute keys in `lib.rs` (`keys`). Add a captured fixture and a test beside the existing ones.
- **Persistent storage.** Implement `SpanStore` (`crates/ariadne-trace-collector/src/store.rs`).
- **Questions and answers** that come up belong in the [FAQ](FAQ.md).

Keep the docs in step with the code: if you change a command, flag, route or environment variable, update [getting started](getting-started.md) and the [reference](reference.md) in the same pull request.
