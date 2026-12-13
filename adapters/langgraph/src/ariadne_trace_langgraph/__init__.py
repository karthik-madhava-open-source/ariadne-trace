"""Ariadne Trace adapter for LangGraph.

Two jobs, per the design spec:

1. Runtime hook: wrap the OpenInference LangChain instrumentor and export its
   spans over OTLP/HTTP to the Ariadne Trace collector.
2. Code linkage: stamp each graph-node and tool span with the user's code
   location (``code.file.path``, ``code.function.name``, ``code.line.number``),
   which stock instrumentors do not emit.

Usage::

    from ariadne_trace_langgraph import instrument, code_location

    tp = instrument(service_name="my-agent")

    @code_location
    def planner(state): ...

    ...
    tp.shutdown()  # flush before exit
"""

from __future__ import annotations

import functools
import inspect
import os
from typing import Any, Callable, TypeVar

from openinference.instrumentation.langchain import LangChainInstrumentor
from opentelemetry import trace
from opentelemetry.exporter.otlp.proto.http.trace_exporter import OTLPSpanExporter
from opentelemetry.sdk.resources import Resource
from opentelemetry.sdk.trace import TracerProvider
from opentelemetry.sdk.trace.export import BatchSpanProcessor, SimpleSpanProcessor, SpanExporter

__all__ = ["instrument", "uninstrument", "code_location", "DEFAULT_ENDPOINT"]

DEFAULT_ENDPOINT = "http://127.0.0.1:4318/v1/traces"

# Resource attribute keys read by the Rust ingest (crates/ariadne-trace-ingest/src/lib.rs, `keys`).
ARIADNE_AGENT_VERSION = "ariadne.agent.version"
ARIADNE_FRAMEWORK = "ariadne.framework"
ARIADNE_TASK_ID = "ariadne.task.id"

CODE_FILE = "code.file.path"
CODE_FUNCTION = "code.function.name"
CODE_LINE = "code.line.number"

_instrumentor: LangChainInstrumentor | None = None

F = TypeVar("F", bound=Callable[..., Any])


def instrument(
    service_name: str,
    endpoint: str | None = None,
    agent_version: str | None = None,
    exporter: SpanExporter | None = None,
    batch: bool = True,
) -> TracerProvider:
    """Instrument LangChain/LangGraph and export spans to the collector.

    ``endpoint`` defaults to ``$ARIADNE_COLLECTOR_ENDPOINT`` or
    ``http://127.0.0.1:4318/v1/traces``. ``agent_version`` defaults to
    ``$ARIADNE_AGENT_VERSION`` (set it to the agent's git SHA). Pass ``exporter`` to
    send spans elsewhere (tests use an in-memory exporter).

    Returns the tracer provider; call ``shutdown()`` on it before exit to flush.
    """
    global _instrumentor
    attrs: dict[str, Any] = {"service.name": service_name, ARIADNE_FRAMEWORK: "langgraph"}
    version = agent_version or os.environ.get("ARIADNE_AGENT_VERSION")
    if version:
        attrs[ARIADNE_AGENT_VERSION] = version

    provider = TracerProvider(resource=Resource.create(attrs))
    if exporter is None:
        exporter = OTLPSpanExporter(endpoint=endpoint or os.environ.get("ARIADNE_COLLECTOR_ENDPOINT", DEFAULT_ENDPOINT))
    provider.add_span_processor(BatchSpanProcessor(exporter) if batch else SimpleSpanProcessor(exporter))

    if _instrumentor is not None:
        _instrumentor.uninstrument()
    _instrumentor = LangChainInstrumentor()
    _instrumentor.instrument(tracer_provider=provider)
    return provider


def uninstrument() -> None:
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

    Apply to LangGraph node functions and to tool functions (under ``@tool``).
    The OpenInference instrumentor makes the node's or tool's span current while
    the function runs, so the attributes land on that span. Sync and async
    functions are both supported.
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
