"""Ariadne Trace adapter for Google ADK (Agent Development Kit).

Two jobs, as for the LangGraph adapter:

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

2. Code linkage: stamp each tool span with the user's code location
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

from opentelemetry import trace
from opentelemetry.exporter.otlp.proto.http.trace_exporter import OTLPSpanExporter
from opentelemetry.sdk.resources import Resource
from opentelemetry.sdk.trace import TracerProvider
from opentelemetry.sdk.trace.export import BatchSpanProcessor, SimpleSpanProcessor, SpanExporter

__all__ = ["instrument", "uninstrument", "code_location", "DEFAULT_ENDPOINT", "FRAMEWORK"]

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
    processor = BatchSpanProcessor(exporter) if batch else SimpleSpanProcessor(exporter)

    uninstrument()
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
    """Remove the OpenInference instrumentor, if this module installed one."""
    global _instrumentor
    if _instrumentor is not None:
        _instrumentor.uninstrument()
        _instrumentor = None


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
