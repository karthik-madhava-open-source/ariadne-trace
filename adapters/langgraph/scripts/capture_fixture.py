"""Run the reference agent once and write its spans as an OTLP protobuf export.

The Rust ingest tests read this file (crates/ariadne-trace-ingest/tests/fixtures/), so it
is a real OpenInference trace rather than a hand-written one. Regenerate it
after changing the reference agent:

    cd adapters/langgraph
    uv run python scripts/capture_fixture.py ../../crates/ariadne-trace-ingest/tests/fixtures/openinference_langgraph.pb

An optional second argument sets the question, to capture runs that take a
different path through the graph (the forward-graph tests use one).
"""

import sys

from opentelemetry.exporter.otlp.proto.common.trace_encoder import encode_spans
from opentelemetry.sdk.trace.export.in_memory_span_exporter import InMemorySpanExporter

from ariadne_trace_langgraph import instrument
from reference_agent.agent import run


def main(out_path: str, question: str = "What is 17% of the 2025 revenue?") -> None:
    exporter = InMemorySpanExporter()
    provider = instrument("langgraph-reference-agent", agent_version="fixture", exporter=exporter, batch=False)
    run(question)
    provider.shutdown()
    spans = exporter.get_finished_spans()
    with open(out_path, "wb") as f:
        f.write(encode_spans(spans).SerializeToString())
    print(f"wrote {len(spans)} spans to {out_path}")


if __name__ == "__main__":
    main(*sys.argv[1:3])
