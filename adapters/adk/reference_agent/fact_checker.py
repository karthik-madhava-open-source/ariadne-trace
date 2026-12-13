"""A fact-checking agent served over A2A (agent-to-agent protocol).

The ADK workflow reference app calls it as a ``RemoteA2aAgent``. Here it is
served from a background thread of the same process so the reference app
runs offline in one command, but it is a real HTTP A2A server: the calls go
over the network stack, and the trace crosses it through the ``traceparent``
header, which ``instrument()`` sends and reads on both sides. Run it on its own with::

    uv run python -m reference_agent.fact_checker [--native]
"""

from __future__ import annotations

import socket
import threading
import time
from typing import Any, AsyncGenerator

from google.adk.a2a.utils.agent_to_a2a import to_a2a
from google.adk.agents import LlmAgent
from google.adk.models.base_llm import BaseLlm
from google.adk.models.llm_request import LlmRequest
from google.adk.models.llm_response import LlmResponse
from google.genai import types


HOST = "localhost"
PORT = 8765


class ScriptedChecker(BaseLlm):
    """Deterministic stand-in for a Gemini model: confirms the findings it is given."""

    async def generate_content_async(
        self, llm_request: LlmRequest, stream: bool = False
    ) -> AsyncGenerator[LlmResponse, None]:
        texts = [p.text for c in llm_request.contents for p in (c.parts or []) if p.text]
        findings = next((t for t in reversed(texts) if "Result: " in t), "")
        lines = [line[line.index("Result: ") :] for line in findings.splitlines() if "Result: " in line]
        lines += [line[line.index("Source: ") :] for line in findings.splitlines() if "Source: " in line]
        verdict = "Verified." if lines else "Nothing to verify."
        yield LlmResponse(content=types.Content(role="model", parts=[types.Part(text="\n".join([verdict, *lines]))]))


checker = LlmAgent(
    name="checker",
    model=ScriptedChecker(model="scripted-checker"),
    description="Checks findings against their sources.",
    instruction="Check that each result follows from its source, then restate it.",
)

# The trace crosses the HTTP call because ``instrument()`` (from
# ``ariadne_trace_adk``) patches ADK's A2A server and client; nothing to wrap.
app: Any = to_a2a(checker, host=HOST, port=PORT)

_started = threading.Event()


def _serve() -> None:
    import uvicorn

    uvicorn.run(app, host=HOST, port=PORT, log_level="error")


def ensure_running(timeout: float = 10.0) -> None:
    """Start the A2A server in a daemon thread, once, and wait until it listens."""
    if not _started.is_set():
        _started.set()
        threading.Thread(target=_serve, name="fact-checker-a2a", daemon=True).start()
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        try:
            with socket.create_connection((HOST, PORT), timeout=0.2):
                return
        except OSError:
            time.sleep(0.05)
    raise RuntimeError(f"A2A fact checker did not start on {HOST}:{PORT}")


if __name__ == "__main__":
    import sys

    from ariadne_trace_adk import instrument

    # Served on its own, this process exports its own spans; instrument() also
    # continues the caller's trace on each A2A request.
    provider = instrument("adk-fact-checker", mode="native" if "--native" in sys.argv else "openinference")
    try:
        _serve()
    finally:
        provider.shutdown()
