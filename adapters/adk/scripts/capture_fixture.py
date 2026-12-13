"""Run the reference agent once and write its spans as an OTLP protobuf export.

The Rust ingest and forward-graph tests read these files, so they are real ADK
traces rather than hand-written ones. Regenerate them after changing the
reference agent (one process per capture, because native mode installs a
global tracer provider):

    cd adapters/adk
    uv run python scripts/capture_fixture.py openinference ../../crates/ariadne-trace-ingest/tests/fixtures/adk_openinference.pb
    uv run python scripts/capture_fixture.py native ../../crates/ariadne-trace-ingest/tests/fixtures/adk_native.pb
    uv run python scripts/capture_fixture.py native ../../crates/ariadne-trace-forward/tests/fixtures/adk_headcount_native.pb \
        "What was the headcount at end of 2025?"

The first argument is the span source (``openinference`` or ``native``); an
optional third sets the question, to capture runs that take a different path.
"""

import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from opentelemetry.exporter.otlp.proto.common.trace_encoder import encode_spans
from opentelemetry.sdk.trace.export.in_memory_span_exporter import InMemorySpanExporter

from ariadne_trace_adk import instrument
from reference_agent.agent import APP_NAME, run


def main(mode: str, out_path: str, question: str = "What is 17% of the 2025 revenue?") -> None:
    exporter = InMemorySpanExporter()
    provider = instrument(APP_NAME, agent_version="fixture", exporter=exporter, batch=False, mode=mode)  # type: ignore[arg-type]
    run(question)
    provider.force_flush()
    spans = exporter.get_finished_spans()
    with open(out_path, "wb") as f:
        f.write(encode_spans(spans).SerializeToString())
    print(f"wrote {len(spans)} {mode} spans to {out_path}")


if __name__ == "__main__":
    main(*sys.argv[1:4])
