"""Capture a small fault-injection suite: N runs of one task, every other run
with one injected fault, written as one OTLP protobuf export (one trace per run).

The Rust blame tests read these (crates/ariadne-trace-blame/tests/fixtures/).
Odd-numbered runs (1, 3, ...) carry the fault; even-numbered runs are clean.
Regenerate after changing the reference agent:

    cd adapters/langgraph
    for f in wrong_doc bad_percent early_stop; do
      uv run python scripts/capture_suite.py ../../crates/ariadne-trace-blame/tests/fixtures/suite_$f.pb $f 6
    done
"""

import os
import sys

from opentelemetry.exporter.otlp.proto.common.trace_encoder import encode_spans
from opentelemetry.sdk.trace.export.in_memory_span_exporter import InMemorySpanExporter

from ariadne_trace_langgraph import instrument
from reference_agent.agent import FAULTS, run

QUESTION = "What is 17% of the 2025 revenue?"
EXPECTED = "714000"


def main(out_path: str, fault: str, n: str = "6") -> None:
    if fault not in FAULTS:
        raise SystemExit(f"unknown fault {fault!r}; expected one of {sorted(FAULTS)}")
    exporter = InMemorySpanExporter()
    provider = instrument("langgraph-reference-agent", agent_version="fixture", exporter=exporter, batch=False)
    for i in range(int(n)):
        if i % 2 == 1:
            os.environ["ARIADNE_FAULT"] = fault
        else:
            os.environ.pop("ARIADNE_FAULT", None)
        answer = run(QUESTION)
        print(f"run {i}: fault={'on' if i % 2 else 'off'} pass={EXPECTED in answer} answer={answer!r}")
    os.environ.pop("ARIADNE_FAULT", None)
    provider.shutdown()
    spans = exporter.get_finished_spans()
    with open(out_path, "wb") as f:
        f.write(encode_spans(spans).SerializeToString())
    print(f"wrote {len(spans)} spans to {out_path}")


if __name__ == "__main__":
    main(*sys.argv[1:4])
