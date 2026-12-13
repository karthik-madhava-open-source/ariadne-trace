"""ADK 2: the workflow reference app (Workflow + MCP toolset + A2A remote
agent) and the adapter's trace-context helpers for A2A."""

import asyncio
import subprocess
import sys
from pathlib import Path

import httpx
from opentelemetry import trace
from opentelemetry.sdk.trace import TracerProvider

from ariadne_trace_adk import (
    instrument_a2a,
    trace_context_middleware,
    traced_httpx_client,
    uninstrument_a2a,
)

ROOT = Path(__file__).resolve().parents[1]


def test_traced_httpx_client_injects_traceparent_and_keeps_hooks():
    seen = {}

    def handler(request: httpx.Request) -> httpx.Response:
        seen.update(request.headers)
        return httpx.Response(200)

    calls = []

    async def mine(request):
        calls.append(request.url.path)

    tracer = TracerProvider().get_tracer("t")

    async def go():
        client = traced_httpx_client(transport=httpx.MockTransport(handler), event_hooks={"request": [mine]})
        async with client:
            with tracer.start_as_current_span("caller") as span:
                await client.get("http://agent.test/x")
                return span.get_span_context()

    ctx = asyncio.run(go())
    assert calls == ["/x"]
    version, trace_id, span_id, _ = seen["traceparent"].split("-")
    assert (int(trace_id, 16), int(span_id, 16)) == (ctx.trace_id, ctx.span_id)


def test_trace_context_middleware_attaches_the_callers_context():
    got = {}

    async def app(scope, receive, send):
        got["ctx"] = trace.get_current_span().get_span_context()

    wrapped = trace_context_middleware(app)
    tp = "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01"
    scope = {"type": "http", "headers": [(b"traceparent", tp.encode())]}
    asyncio.run(wrapped(scope, None, None))
    assert got["ctx"].trace_id == 0x0AF7651916CD43DD8448EB211C80319C
    assert got["ctx"].span_id == 0xB7AD6B7169203331 and got["ctx"].is_remote
    # Outside the request, the context is detached again.
    assert not trace.get_current_span().get_span_context().is_valid


def test_instrument_a2a_patches_the_remote_agent_client_and_the_executor():
    from google.adk.a2a.executor.a2a_agent_executor import A2aAgentExecutor
    from google.adk.agents.remote_a2a_agent import RemoteA2aAgent

    original = (RemoteA2aAgent._ensure_httpx_client, A2aAgentExecutor.execute)
    assert instrument_a2a() and instrument_a2a()  # idempotent
    try:
        assert (RemoteA2aAgent._ensure_httpx_client, A2aAgentExecutor.execute) != original

        # A client the user passes in gets the hook too, once.
        seen = {}

        def handler(request):
            seen.update(request.headers)
            return httpx.Response(200)

        client = httpx.AsyncClient(transport=httpx.MockTransport(handler))
        agent = RemoteA2aAgent(name="r", agent_card="http://agent.test/card.json", httpx_client=client)
        tracer = TracerProvider().get_tracer("t")

        async def go():
            await agent._ensure_httpx_client()
            await agent._ensure_httpx_client()
            with tracer.start_as_current_span("caller") as span:
                await client.get("http://agent.test/x")
                return span.get_span_context()

        ctx = asyncio.run(go())
        assert len(client.event_hooks["request"]) == 1
        assert seen["traceparent"].split("-")[1] == format(ctx.trace_id, "032x")

        # The executor runs with the caller's context from the request headers.
        got = {}

        async def fake_execute(self, context, queue):
            got["ctx"] = trace.get_current_span().get_span_context()

        class Call:
            state = {"headers": {"traceparent": "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01"}}

        class Req:
            call_context = Call()

        uninstrument_a2a()
        A2aAgentExecutor.execute = fake_execute
        try:
            instrument_a2a()
            asyncio.run(A2aAgentExecutor.execute(None, Req(), None))
        finally:
            uninstrument_a2a()
            A2aAgentExecutor.execute = original[1]
        assert got["ctx"].trace_id == 0x0AF7651916CD43DD8448EB211C80319C and got["ctx"].is_remote
    finally:
        uninstrument_a2a()
    assert (RemoteA2aAgent._ensure_httpx_client, A2aAgentExecutor.execute) == original


# The workflow app starts the A2A server and an MCP stdio subprocess, and
# native mode installs the global tracer provider: run each in its own process.
WORKFLOW = """
import sys
from opentelemetry.sdk.trace.export.in_memory_span_exporter import InMemorySpanExporter
from ariadne_trace_adk import instrument
from reference_agent.workflow_app import run
exp = InMemorySpanExporter()
tp = instrument("adk2-test", exporter=exp, batch=False, mode=sys.argv[1])
answers = [run(q) for q in sys.argv[2:]]
tp.force_flush()
spans = exp.get_finished_spans()
print(repr(answers))
print(repr(sorted(s.name for s in spans)))
print(len({s.context.trace_id for s in spans}))
"""


def _workflow(mode: str, *questions: str):
    out = subprocess.run(
        [sys.executable, "-c", WORKFLOW, mode, *questions], cwd=ROOT, capture_output=True, text=True, timeout=180
    )
    assert out.returncode == 0, out.stderr
    answers, names, traces = out.stdout.strip().splitlines()[-3:]
    return eval(answers), eval(names), int(traces)


def test_workflow_app_routes_calls_mcp_and_the_remote_checker_in_one_trace():
    # instrument() alone carries the trace over A2A: the app uses no helpers.
    answers, names, traces = _workflow("native", "What is 17% of the 2025 revenue?")
    assert answers[0].startswith("The answer is 714000.0 USD"), answers
    for name in [
        "invoke_workflow research_workflow",
        "invoke_node classify",
        "invoke_agent analyst",
        "execute_tool find_passage",
        "execute_tool arithmetic",
        "invoke_agent fact_checker",
        "invoke_workflow checker",
        "invoke_agent checker",
        "invoke_agent reporter",
    ]:
        assert name in names, (name, names)
    assert "invoke_node decline" not in names
    # The A2A server's spans join the caller's trace.
    assert traces == 1


def test_workflow_app_declines_off_topic_questions():
    answers, names, _ = _workflow("native", "Will it rain tomorrow?")
    assert answers == ["I can only answer questions about internal documents."]
    assert "invoke_node decline" in names and "invoke_agent analyst" not in names


def test_workflow_app_under_openinference():
    answers, names, traces = _workflow("openinference", "What was the headcount at end of 2025?")
    assert answers[0].startswith("From the documents: HR summary"), answers
    for name in ["invocation [adk-workflow-app]", "agent_run [analyst]", "invocation [checker]", "agent_run [reporter]"]:
        assert name in names, (name, names)
    assert traces == 1
