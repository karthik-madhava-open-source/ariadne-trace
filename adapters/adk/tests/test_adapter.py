import subprocess
import sys
from pathlib import Path

import pytest
from opentelemetry.sdk.trace.export.in_memory_span_exporter import InMemorySpanExporter

from ariadne_trace_adk import CODE_FILE, CODE_FUNCTION, CODE_LINE, instrument, uninstrument

ROOT = Path(__file__).resolve().parents[1]


def _spans(question: str = "What is 17% of the 2025 revenue?"):
    from reference_agent.agent import run

    exporter = InMemorySpanExporter()
    provider = instrument("test-agent", agent_version="abc123", exporter=exporter, batch=False)
    try:
        answer = run(question)
    finally:
        provider.shutdown()
        uninstrument()
    return answer, exporter.get_finished_spans()


def test_reference_agent_answers_deterministically():
    answer, _ = _spans()
    assert answer.startswith("The answer is 714000.0 USD")
    answer, _ = _spans("What was the headcount at end of 2025?")
    assert answer == "From the documents: HR summary: headcount at end of 2025 was 58."


def test_openinference_spans_cover_agents_models_and_tools():
    _, spans = _spans()
    kinds = [s.attributes.get("openinference.span.kind") for s in spans]
    assert kinds.count("AGENT") == 4
    assert kinds.count("LLM") == 5
    assert kinds.count("TOOL") == 3


def test_code_location_lands_on_tool_spans():
    _, spans = _spans()
    stamped = {s.name: s.attributes for s in spans if CODE_FILE in s.attributes}
    assert set(stamped) == {"execute_tool search_docs", "execute_tool calculator"}
    calc = stamped["execute_tool calculator"]
    assert calc[CODE_FILE] == "reference_agent/agent.py"
    assert calc[CODE_FUNCTION] == "calculator"
    assert calc[CODE_LINE] > 0


def test_resource_carries_framework_and_version():
    _, spans = _spans()
    res = spans[0].resource.attributes
    assert res["service.name"] == "test-agent"
    assert res["ariadne.framework"] == "google-adk"
    assert res["ariadne.agent.version"] == "abc123"


def test_unknown_mode_is_rejected():
    with pytest.raises(ValueError):
        instrument("x", mode="bogus")  # type: ignore[arg-type]


NATIVE = """
from opentelemetry.sdk.trace.export.in_memory_span_exporter import InMemorySpanExporter
from ariadne_trace_adk import instrument
from reference_agent.agent import run
exp = InMemorySpanExporter()
tp = instrument("native-test", exporter=exp, batch=False, mode="native")
run("What is 17% of the 2025 revenue?")
tp.force_flush()
spans = exp.get_finished_spans()
ops = [s.attributes.get("gen_ai.operation.name") for s in spans]
assert ops.count("invoke_workflow") == 1 and ops.count("invoke_agent") == 4, ops
assert ops.count("generate_content") == 5 and ops.count("execute_tool") == 3, ops
llm = next(s for s in spans if s.attributes.get("gen_ai.operation.name") == "generate_content")
assert "17% of the 2025 revenue" in llm.attributes["gen_ai.input.messages"]
calc = next(s for s in spans if s.name == "execute_tool calculator")
assert calc.attributes["code.function.name"] == "calculator"
assert "714000.0" in calc.attributes["gen_ai.tool.call.result"]
assert spans[0].resource.attributes["ariadne.framework"] == "google-adk"
print("ok")
"""


def test_native_mode_exports_adk_genai_spans_with_content():
    # Its own process: native mode installs the global tracer provider.
    out = subprocess.run([sys.executable, "-c", NATIVE], cwd=ROOT, capture_output=True, text=True)
    assert out.returncode == 0, out.stderr
    assert out.stdout.strip().endswith("ok")
