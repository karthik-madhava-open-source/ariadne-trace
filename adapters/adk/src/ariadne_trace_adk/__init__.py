"""Ariadne Trace adapter for Google ADK (Agent Development Kit).

Three jobs (the LangGraph adapter has the first and last):

1. Runtime hook: export ADK's spans over OTLP/HTTP to the Ariadne Trace
   collector. Two span sources are supported:

   - ``mode="openinference"`` (default) wraps the OpenInference Google ADK
     instrumentor. Every span carries ``input.value`` / ``output.value``, so
     the run's input and final answer are on the root span.
   - ``mode="native"`` uses the OTel GenAI spans ADK emits itself
     (``invoke_workflow``, ``invoke_agent``, ``generate_content``,
     ``execute_tool``), and turns on message-content capture so model and
     tool inputs and outputs land on the spans. The tracer provider becomes
     the global one, because ADK's tracer reads it.

2. Agent-to-agent (A2A) calls: ADK's A2A client and server do not carry
   the trace across the HTTP call, so a remote agent's spans start a trace
   of their own. ``instrument()`` fixes both sides by default (``a2a=True``):
   every ``RemoteA2aAgent`` sends the W3C ``traceparent`` header and every
   ADK A2A server (``to_a2a``, ``A2aAgentExecutor``) continues it, so the
   remote agent's spans join the caller's run. Call it in both processes.
   Without ``instrument()`` (your own OpenTelemetry setup), call
   ``instrument_a2a()``, or use ``traced_httpx_client()`` and
   ``trace_context_middleware()`` directly.

3. Code linkage: stamp each tool span with the user's code location
   (``code.file.path``, ``code.function.name``, ``code.line.number``), which
   neither span source emits. Agents, models and tools are also matched to
   source by their registered names, so this is optional.

Usage::

    from ariadne_trace_adk import instrument, code_location

    tp = instrument(service_name="my-agent")

    @code_location
    def search_docs(query: str) -> str: ...

    ...
    tp.shutdown()  # flush before exit
"""

from __future__ import annotations

import functools
import inspect
import os
from typing import Any, Callable, Literal, TypeVar

from opentelemetry import context as otel_context
from opentelemetry import propagate, trace
from opentelemetry.exporter.otlp.proto.http.trace_exporter import OTLPSpanExporter
from opentelemetry.sdk.resources import Resource
from opentelemetry.sdk.trace import TracerProvider
from opentelemetry.sdk.trace.export import BatchSpanProcessor, SimpleSpanProcessor, SpanExporter

__all__ = [
    "instrument",
    "uninstrument",
    "code_location",
    "instrument_a2a",
    "uninstrument_a2a",
    "traced_httpx_client",
    "trace_context_middleware",
    "DEFAULT_ENDPOINT",
    "FRAMEWORK",
]

DEFAULT_ENDPOINT = "http://127.0.0.1:4318/v1/traces"
FRAMEWORK = "google-adk"

# Resource attribute keys read by the Rust ingest (crates/ariadne-trace-ingest/src/lib.rs, `keys`).
ARIADNE_AGENT_VERSION = "ariadne.agent.version"
ARIADNE_FRAMEWORK = "ariadne.framework"
ARIADNE_TASK_ID = "ariadne.task.id"

CODE_FILE = "code.file.path"
CODE_FUNCTION = "code.function.name"
CODE_LINE = "code.line.number"

# ADK reads these when it builds each invocation's telemetry config.
_NATIVE_CONTENT_ENV = {
    "OTEL_SEMCONV_STABILITY_OPT_IN": "gen_ai_latest_experimental",
    "OTEL_INSTRUMENTATION_GENAI_CAPTURE_MESSAGE_CONTENT": "SPAN_ONLY",
}

Mode = Literal["openinference", "native"]

_instrumentor: Any = None

F = TypeVar("F", bound=Callable[..., Any])


def instrument(
    service_name: str,
    endpoint: str | None = None,
    agent_version: str | None = None,
    exporter: SpanExporter | None = None,
    batch: bool = True,
    mode: Mode = "openinference",
    capture_content: bool = True,
    a2a: bool = True,
) -> TracerProvider:
    """Instrument Google ADK and export spans to the collector.

    ``endpoint`` defaults to ``$ARIADNE_COLLECTOR_ENDPOINT`` or
    ``http://127.0.0.1:4318/v1/traces``. ``agent_version`` defaults to
    ``$ARIADNE_AGENT_VERSION`` (set it to the agent's git SHA). Pass
    ``exporter`` to send spans elsewhere (tests use an in-memory exporter).

    ``mode`` picks the span source (see the module docstring). In native mode
    ``capture_content`` sets ADK's content-capture variables unless they are
    already set; without content the reverse trace has no data flow to follow.
    Native mode installs the provider globally, and OpenTelemetry allows that
    once per process: if a global SDK provider already exists, the exporter
    is added to it and it is returned instead.

    ``a2a`` (default on) calls ``instrument_a2a()``, so A2A calls between ADK
    agents stay in one trace. It does nothing when ADK's A2A extra
    (``google-adk[a2a]``) is not installed.

    Returns the tracer provider; call ``shutdown()`` on it before exit to flush.
    """
    global _instrumentor
    if mode not in ("openinference", "native"):
        raise ValueError(f"unknown mode {mode!r}: use 'openinference' or 'native'")

    attrs: dict[str, Any] = {"service.name": service_name, ARIADNE_FRAMEWORK: FRAMEWORK}
    version = agent_version or os.environ.get("ARIADNE_AGENT_VERSION")
    if version:
        attrs[ARIADNE_AGENT_VERSION] = version

    if exporter is None:
        exporter = OTLPSpanExporter(endpoint=endpoint or os.environ.get("ARIADNE_COLLECTOR_ENDPOINT", DEFAULT_ENDPOINT))
    exporter = _DropScopes(exporter, _NOISE_SCOPES)
    processor = BatchSpanProcessor(exporter) if batch else SimpleSpanProcessor(exporter)

    uninstrument()
    if a2a:
        instrument_a2a()
    if mode == "openinference":
        from openinference.instrumentation.google_adk import GoogleADKInstrumentor

        provider = TracerProvider(resource=Resource.create(attrs))
        provider.add_span_processor(processor)
        _instrumentor = GoogleADKInstrumentor()
        _instrumentor.instrument(tracer_provider=provider)
        return provider

    if capture_content:
        for key, value in _NATIVE_CONTENT_ENV.items():
            os.environ.setdefault(key, value)
    existing = trace.get_tracer_provider()
    if isinstance(existing, TracerProvider):
        existing.add_span_processor(processor)
        return existing
    provider = TracerProvider(resource=Resource.create(attrs))
    provider.add_span_processor(processor)
    trace.set_tracer_provider(provider)
    return provider


def uninstrument() -> None:
    """Remove the OpenInference instrumentor and the A2A patches, if installed."""
    global _instrumentor
    if _instrumentor is not None:
        _instrumentor.uninstrument()
        _instrumentor = None
    uninstrument_a2a()


# Instrumentation scopes whose spans are SDK internals, not agent steps. The
# A2A SDK traces its request handler and event queue (when a global provider
# is set, as in native mode); those spans start before the caller's context is
# restored, so each would show up as a run of its own.
_NOISE_SCOPES = frozenset({"a2a-python-sdk"})


class _DropScopes(SpanExporter):
    """Forward spans to ``inner`` except those from the given scopes."""

    def __init__(self, inner: SpanExporter, scopes: frozenset[str]) -> None:
        self._inner = inner
        self._scopes = scopes

    def export(self, spans: Any) -> Any:
        from opentelemetry.sdk.trace.export import SpanExportResult

        kept = [s for s in spans if not (s.instrumentation_scope and s.instrumentation_scope.name in self._scopes)]
        return self._inner.export(kept) if kept else SpanExportResult.SUCCESS

    def shutdown(self) -> None:
        self._inner.shutdown()

    def force_flush(self, timeout_millis: int = 30000) -> bool:
        return self._inner.force_flush(timeout_millis)


_A2A_PATCHES: list[tuple[Any, str, Any]] = []
_TRACED = "_ariadne_trace_traced"


def _inject_hook() -> Callable[..., Any]:
    async def inject(request: Any) -> None:
        propagate.inject(request.headers)

    setattr(inject, _TRACED, True)
    return inject


def _add_inject_hook(client: Any) -> Any:
    hooks = client.event_hooks
    if not any(getattr(h, _TRACED, False) for h in hooks.get("request", [])):
        hooks["request"] = [*hooks.get("request", []), _inject_hook()]
        client.event_hooks = hooks
    return client


def instrument_a2a() -> bool:
    """Carry the trace across ADK's A2A calls, in this process.

    Patches ADK's classes, so it works however and wherever the agents are
    built: every ``RemoteA2aAgent`` adds a ``traceparent`` header to its
    requests (also on an ``httpx_client`` you pass in), and ADK's A2A executor
    (behind ``to_a2a``) makes the incoming trace context current while it runs
    the served agent. Run it in the calling and the serving process.
    ``instrument()`` calls it for you. Idempotent; returns False when ADK's A2A
    support is not installed.
    """
    if _A2A_PATCHES:
        return True
    try:
        from google.adk.a2a.executor.a2a_agent_executor import A2aAgentExecutor
        from google.adk.agents.remote_a2a_agent import RemoteA2aAgent
    except ImportError:
        return False

    ensure = RemoteA2aAgent._ensure_httpx_client

    @functools.wraps(ensure)
    async def traced_ensure(self: Any, *args: Any, **kwargs: Any) -> Any:
        return _add_inject_hook(await ensure(self, *args, **kwargs))

    execute = A2aAgentExecutor.execute

    @functools.wraps(execute)
    async def traced_execute(self: Any, context: Any, *args: Any, **kwargs: Any) -> Any:
        call_context = getattr(context, "call_context", None)
        incoming = propagate.extract((getattr(call_context, "state", None) or {}).get("headers") or {})
        if not trace.get_current_span(incoming).get_span_context().is_valid:
            return await execute(self, context, *args, **kwargs)
        token = otel_context.attach(incoming)
        try:
            return await execute(self, context, *args, **kwargs)
        finally:
            otel_context.detach(token)

    for cls, name, new in [(RemoteA2aAgent, "_ensure_httpx_client", traced_ensure), (A2aAgentExecutor, "execute", traced_execute)]:
        _A2A_PATCHES.append((cls, name, cls.__dict__[name]))
        setattr(cls, name, new)
    return True


def uninstrument_a2a() -> None:
    """Undo ``instrument_a2a()``."""
    while _A2A_PATCHES:
        cls, name, original = _A2A_PATCHES.pop()
        setattr(cls, name, original)


def _location(fn: Callable[..., Any]) -> dict[str, Any]:
    target = inspect.unwrap(fn)
    attrs: dict[str, Any] = {CODE_FUNCTION: getattr(target, "__qualname__", getattr(target, "__name__", repr(target)))}
    try:
        attrs[CODE_FILE] = os.path.relpath(inspect.getsourcefile(target) or "", os.getcwd())
        attrs[CODE_LINE] = inspect.getsourcelines(target)[1]
    except (OSError, TypeError):
        pass
    return attrs


def code_location(fn: F) -> F:
    """Stamp the current span with ``fn``'s source location each time it runs.

    Apply to ADK tool functions (the functions you pass in ``tools=[...]``) and
    to callbacks. ADK makes the tool's ``execute_tool`` span current while the
    function runs, so the attributes land on that span. The wrapper keeps the
    function's name, docstring and signature, which ADK reads to build the
    tool declaration. Sync and async functions are both supported.
    """
    attrs = _location(fn)

    if inspect.iscoroutinefunction(fn):

        @functools.wraps(fn)
        async def async_wrapper(*args: Any, **kwargs: Any) -> Any:
            trace.get_current_span().set_attributes(attrs)
            return await fn(*args, **kwargs)

        return async_wrapper  # type: ignore[return-value]

    @functools.wraps(fn)
    def wrapper(*args: Any, **kwargs: Any) -> Any:
        trace.get_current_span().set_attributes(attrs)
        return fn(*args, **kwargs)

    return wrapper  # type: ignore[return-value]


def traced_httpx_client(**kwargs: Any) -> Any:
    """An ``httpx.AsyncClient`` that sends the current trace context.

    Not needed after ``instrument()`` / ``instrument_a2a()``. Use it for A2A
    or other HTTP calls those do not cover, for example from a client that is
    not ADK, or pass it to ``RemoteA2aAgent(..., httpx_client=...)`` when you
    do not patch ADK. Each request carries a W3C ``traceparent`` header.
    Keyword arguments go to ``httpx.AsyncClient``; existing request hooks are
    kept.
    """
    import httpx

    hooks = dict(kwargs.pop("event_hooks", None) or {})
    hooks["request"] = [*hooks.get("request", []), _inject_hook()]
    kwargs.setdefault("timeout", 60.0)
    return httpx.AsyncClient(event_hooks=hooks, **kwargs)


def trace_context_middleware(app: Any) -> Any:
    """Wrap an ASGI app (such as ``to_a2a(agent)``) to continue incoming traces.

    Not needed for ``to_a2a`` after ``instrument()`` / ``instrument_a2a()``.
    Use it for an A2A server that is not ADK's executor, or for any ASGI app
    that should join its callers' traces.

    Reads the W3C trace context from each HTTP request's headers and makes it
    current while the request is handled, so the served agent's spans become
    children of the caller's span, in the caller's trace.
    """

    async def wrapped(scope: dict[str, Any], receive: Any, send: Any) -> None:
        if scope.get("type") != "http":
            await app(scope, receive, send)
            return
        carrier = {k.decode("latin-1"): v.decode("latin-1") for k, v in scope.get("headers", [])}
        token = otel_context.attach(propagate.extract(carrier))
        try:
            await app(scope, receive, send)
        finally:
            otel_context.detach(token)

    return wrapped
