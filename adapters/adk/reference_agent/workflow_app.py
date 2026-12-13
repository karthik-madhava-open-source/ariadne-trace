"""ADK 2 reference app for Ariadne Trace: a graph ``Workflow`` with an MCP
toolset and an agent-to-agent (A2A) call.

The same research assistant as ``agent.py``, built from ADK 2 parts:

- a ``Workflow`` graph: a ``classify`` function node routes research
  questions to the ``analyst`` agent and anything else to ``decline``;
  then ``analyst`` -> ``fact_checker`` -> ``reporter``;
- the analyst's document search comes from an MCP server
  (``docs_server.py``) through ``McpToolset`` over stdio, next to a local
  function tool;
- ``fact_checker`` is a ``RemoteA2aAgent``: an agent served over A2A
  (``fact_checker.py``), called over HTTP with the trace carried across.

Models are scripted, so it runs offline with no API key. Run it against a
local collector::

    cargo run -p ariadne-trace-collector &
    uv run python -m reference_agent.workflow_app "What is 17% of the 2025 revenue?"

Add ``--native`` to export ADK's own OTel GenAI spans instead of OpenInference.
"""

from __future__ import annotations

import asyncio
import json
import sys
from pathlib import Path
from typing import Any, AsyncGenerator

from google.adk.a2a.agent import RemoteA2aAgent
from google.adk.agents import LlmAgent
from google.adk.events.event import Event
from google.adk.models.base_llm import BaseLlm
from google.adk.models.llm_request import LlmRequest
from google.adk.models.llm_response import LlmResponse
from google.adk.runners import InMemoryRunner
from google.adk.tools.mcp_tool import McpToolset, StdioConnectionParams
from google.adk.workflow import Workflow
from google.genai import types
from mcp import StdioServerParameters

from ariadne_trace_adk import code_location, instrument, traced_httpx_client
from reference_agent import fact_checker as remote

APP_NAME = "adk-workflow-app"
TOPICS = ("revenue", "headcount")

# --- Tools -------------------------------------------------------------------


@code_location
def arithmetic(expression: str) -> str:
    """Evaluate a basic arithmetic expression such as '4200000 * 0.17'."""
    allowed = set("0123456789.+-*/() ")
    if not set(expression) <= allowed:
        return "error: unsupported characters"
    return str(round(eval(expression, {"__builtins__": {}}), 2))  # noqa: S307 - input is filtered above


docs_toolset = McpToolset(
    connection_params=StdioConnectionParams(
        server_params=StdioServerParameters(
            command=sys.executable,
            args=[str(Path(__file__).with_name("docs_server.py"))],
        ),
        timeout=30,
    ),
    tool_filter=["find_passage"],
)

# --- Scripted models ---------------------------------------------------------


def _usage(parts: list[types.Part], out: types.Part) -> types.GenerateContentResponseUsageMetadata:
    n_in = sum(len(str(p.text or "").split()) for p in parts)
    n_out = len(str(out.text or "").split()) + (5 if out.function_call else 0)
    return types.GenerateContentResponseUsageMetadata(
        prompt_token_count=n_in, candidates_token_count=n_out, total_token_count=n_in + n_out
    )


class ScriptedLlm(BaseLlm):
    """Deterministic stand-in for a Gemini model.

    Planner role: calls ``find_passage`` (MCP), then ``arithmetic`` when the
    question asks for a percentage, then reports ``Result`` and ``Source``.
    Writer role: turns the findings (injected into its instruction from the
    analyst's ``output_key``) into a one-sentence answer.
    """

    role: str = "planner"

    async def generate_content_async(
        self, llm_request: LlmRequest, stream: bool = False
    ) -> AsyncGenerator[LlmResponse, None]:
        parts = [p for c in llm_request.contents for p in (c.parts or [])]
        texts = [p.text for p in parts if p.text]
        if self.role == "planner":
            results = [_result_text(p.function_response.response) for p in parts if p.function_response]
            part = self._plan(texts[0] if texts else "", results)
        else:
            part = types.Part(text=self._write([str(llm_request.config.system_instruction or ""), *texts]))
        yield LlmResponse(content=types.Content(role="model", parts=[part]), usage_metadata=_usage(parts, part))

    def _plan(self, question: str, results: list[str]) -> types.Part:
        if not results:
            topic = next((t for t in TOPICS if t in question.lower()), question)
            return _call("find_passage", {"query": topic}, 0)
        if len(results) == 1 and "%" in question:
            pct = float(question.split("%")[0].split()[-1]) / 100
            return _call("arithmetic", {"expression": f"{_first_amount(results[0])} * {pct}"}, 1)
        result = results[1] if len(results) > 1 else "none"
        return types.Part(text=f"Result: {result}\nSource: {results[0]}")

    def _write(self, texts: list[str]) -> str:
        checked = next((t for t in reversed(texts) if "Source: " in t), "")
        fields = dict(
            line[line.index(k) :].split(": ", 1)
            for line in checked.splitlines()
            for k in ("Result: ", "Source: ")
            if k in line
        )
        if fields.get("Result", "none") != "none":
            return f"The answer is {fields['Result']} USD (source: {fields.get('Source', '')})"
        return f"From the documents: {fields.get('Source', 'nothing found')}"


def _result_text(response: Any) -> str:
    """Text of a tool result: a function tool's ``result`` or an MCP tool's content."""
    response = response or {}
    if "result" in response:
        return str(response["result"])
    return " ".join(c.get("text", "") for c in response.get("content", []) if isinstance(c, dict))


def _call(name: str, args: dict[str, Any], step: int) -> types.Part:
    return types.Part(function_call=types.FunctionCall(id=f"call_{name}_{step}", name=name, args=args))


def _first_amount(text: str) -> int:
    for token in text.replace(",", "").split():
        if token.isdigit() and len(token) > 4:
            return int(token)
    return 0


# --- Nodes and agents --------------------------------------------------------


@code_location
def classify(node_input: Any) -> Event:
    """Route questions about internal documents to research, the rest to decline."""
    text = " ".join(p.text or "" for p in getattr(node_input, "parts", None) or []) or str(node_input)
    route = "research" if any(t in text.lower() for t in TOPICS) else "other"
    return Event(output=node_input, route=route)


@code_location
def decline(node_input: Any) -> str:
    return "I can only answer questions about internal documents."


analyst = LlmAgent(
    name="analyst",
    model=ScriptedLlm(model="scripted-analyst", role="planner"),
    description="Finds facts in internal documents and does arithmetic on them.",
    instruction="You are a research assistant. Use tools to find facts, then report them.",
    tools=[docs_toolset, arithmetic],
    output_key="findings",
)

fact_checker = RemoteA2aAgent(
    name="fact_checker",
    agent_card="http://localhost:8765/.well-known/agent-card.json",
    description="Checks findings against their sources (remote, over A2A).",
    httpx_client=traced_httpx_client(),
)

reporter = LlmAgent(
    name="reporter",
    model=ScriptedLlm(model="scripted-reporter", role="writer"),
    description="Writes the final answer.",
    instruction="Write a one-sentence answer from these findings:\n{findings}",
)

root_agent = Workflow(
    name="research_workflow",
    edges=[
        ("START", classify, {"research": analyst, "other": decline}),
        (analyst, fact_checker, reporter),
    ],
)


# --- Running -----------------------------------------------------------------


async def run_async(question: str) -> str:
    remote.ensure_running()
    runner = InMemoryRunner(agent=root_agent, app_name=APP_NAME)
    session = await runner.session_service.create_session(app_name=APP_NAME, user_id="user")
    message = types.Content(role="user", parts=[types.Part(text=question)])
    answer = ""
    async for event in runner.run_async(user_id="user", session_id=session.id, new_message=message):
        if event.author == "reporter" and event.content and event.content.parts:
            answer = event.content.parts[0].text or answer
        elif isinstance(event.output, str):
            answer = event.output
    await runner.close()
    return answer


def run(question: str) -> str:
    return asyncio.run(run_async(question))


def main(argv: list[str]) -> int:
    native = "--native" in argv
    args = [a for a in argv[1:] if a != "--native"]
    question = args[0] if args else "What is 17% of the 2025 revenue?"
    provider = instrument(service_name=APP_NAME, mode="native" if native else "openinference")
    try:
        answer = run(question)
    finally:
        provider.shutdown()
    print(json.dumps({"question": question, "answer": answer}))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
