from opentelemetry.sdk.trace.export.in_memory_span_exporter import InMemorySpanExporter

from ariadne_trace_langgraph import CODE_FILE, CODE_FUNCTION, CODE_LINE, instrument, uninstrument


def _spans():
    from reference_agent.agent import run

    exporter = InMemorySpanExporter()
    provider = instrument("test-agent", agent_version="abc123", exporter=exporter, batch=False)
    try:
        answer = run("What is 17% of the 2025 revenue?")
    finally:
        provider.shutdown()
        uninstrument()
    return answer, exporter.get_finished_spans()


def test_reference_agent_answers_deterministically():
    answer, _ = _spans()
    assert answer.startswith("The answer is 714000.0 USD")


def test_code_location_lands_on_node_and_tool_spans():
    _, spans = _spans()
    stamped = {s.name: s.attributes for s in spans if CODE_FILE in s.attributes}
    assert {"planner", "writer", "route_after_planner", "search_docs", "calculator"} <= set(stamped)
    planner = stamped["planner"]
    assert planner[CODE_FILE] == "reference_agent/agent.py"
    assert planner[CODE_FUNCTION] == "planner"
    assert planner[CODE_LINE] > 0


def test_resource_carries_framework_and_version():
    _, spans = _spans()
    res = spans[0].resource.attributes
    assert res["service.name"] == "test-agent"
    assert res["ariadne.framework"] == "langgraph"
    assert res["ariadne.agent.version"] == "abc123"
