"""Run a reference app once and write its spans as an OTLP protobuf export.

The Rust ingest and forward-graph tests read these files, so they are real ADK
traces rather than hand-written ones. Regenerate them after changing a
reference app (one process per capture, because native mode installs a global
tracer provider):

    cd adapters/adk
    F=../../crates/ariadne-trace-ingest/tests/fixtures G=../../crates/ariadne-trace-forward/tests/fixtures
    uv run python scripts/capture_fixture.py openinference $F/adk_openinference.pb
    uv run python scripts/capture_fixture.py native $F/adk_native.pb
    uv run python scripts/capture_fixture.py native $G/adk_headcount_native.pb --question "What was the headcount at end of 2025?"
    uv run python scripts/capture_fixture.py native $F/adk2_workflow_native.pb --app workflow
    uv run python scripts/capture_fixture.py openinference $F/adk2_workflow_openinference.pb --app workflow
    uv run python scripts/capture_fixture.py native $G/adk2_workflow_declined_native.pb --app workflow --question "Will it rain tomorrow?"

``--app agent`` (default) runs ``reference_agent/agent.py``; ``--app workflow``
runs the ADK 2 workflow app (``reference_agent/workflow_app.py``).
"""

import argparse
import importlib
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from opentelemetry.exporter.otlp.proto.common.trace_encoder import encode_spans
from opentelemetry.sdk.trace.export.in_memory_span_exporter import InMemorySpanExporter

from ariadne_trace_adk import instrument

APPS = {"agent": "reference_agent.agent", "workflow": "reference_agent.workflow_app"}


def main() -> None:
    p = argparse.ArgumentParser()
    p.add_argument("mode", choices=["openinference", "native"])
    p.add_argument("out")
    p.add_argument("--app", choices=sorted(APPS), default="agent")
    p.add_argument("--question", default="What is 17% of the 2025 revenue?")
    a = p.parse_args()

    app = importlib.import_module(APPS[a.app])
    exporter = InMemorySpanExporter()
    provider = instrument(app.APP_NAME, agent_version="fixture", exporter=exporter, batch=False, mode=a.mode)
    app.run(a.question)
    provider.force_flush()
    spans = exporter.get_finished_spans()
    with open(a.out, "wb") as f:
        f.write(encode_spans(spans).SerializeToString())
    print(f"wrote {len(spans)} {a.mode} spans from {a.app} to {a.out}")


if __name__ == "__main__":
    main()
