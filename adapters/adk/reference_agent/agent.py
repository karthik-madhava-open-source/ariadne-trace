"""Reference Google ADK agent for Ariadne Trace.

The same research assistant as the LangGraph reference agent, built from ADK
parts: a ``coordinator`` LLM agent hands off to a ``research_pipeline``
``SequentialAgent``, whose ``researcher`` agent calls tools and whose
``writer`` agent drafts the answer. The models are scripted and deterministic,
so the agent runs offline with no API key and every run produces the same
trace shape. It exercises a hand-off (``transfer_to_agent``), a workflow agent
with sub-agents, function tools, and three model clients.

Run it against a local collector::

    cargo run -p ariadne-trace-collector &
    uv run python -m reference_agent.agent "What is 17% of the 2025 revenue?"

Add ``--native`` to export ADK's own OTel GenAI spans instead of OpenInference.
"""

from __future__ import annotations

import asyncio
import json
import sys
from typing import Any, AsyncGenerator

from google.adk.agents import LlmAgent, SequentialAgent
from google.adk.models.base_llm import BaseLlm
from google.adk.models.llm_request import LlmRequest
from google.adk.models.llm_response import LlmResponse
from google.adk.runners import InMemoryRunner
from google.genai import types

from ariadne_trace_adk import code_location, instrument

APP_NAME = "adk-reference-agent"

# --- Tools -------------------------------------------------------------------

DOCS = {
    "revenue": "Annual report: 2025 revenue was 4,200,000 USD, up 12% on 2024.",
    "headcount": "HR summary: headcount at end of 2025 was 58.",
}


@code_location
def search_docs(query: str) -> str:
    """Search internal documents and return the best matching passage."""
    for key, passage in DOCS.items():
        if key in query.lower():
            return passage
    return "No matching document."


@code_location
def calculator(expression: str) -> str:
    """Evaluate a basic arithmetic expression such as '4200000 * 0.17'."""
    allowed = set("0123456789.+-*/() ")
    if not set(expression) <= allowed:
        return "error: unsupported characters"
    return str(round(eval(expression, {"__builtins__": {}}), 2))  # noqa: S307 - input is filtered above


# --- Scripted model ----------------------------------------------------------


class ScriptedLlm(BaseLlm):
    """Deterministic stand-in for a Gemini model.

    Coordinator role: hands off to the research pipeline. Planner role: first
    turn calls ``search_docs``; once a document is back and the question asks
    for a percentage, calls ``calculator``; then reports its findings. Writer
    role: turns the findings (injected into its instruction) into an answer.
    """

    role: str = "planner"

    async def generate_content_async(
        self, llm_request: LlmRequest, stream: bool = False
    ) -> AsyncGenerator[LlmResponse, None]:
        parts = [p for c in llm_request.contents for p in (c.parts or [])]
        question = next((p.text for p in parts if p.text), "")
        results = [p.function_response for p in parts if p.function_response]
        if self.role == "coordinator":
            part = _call("transfer_to_agent", {"agent_name": "research_pipeline"}, 0)
        elif self.role == "planner":
            part = self._plan(question, [str((r.response or {}).get("result", "")) for r in results])
        else:
            part = types.Part(text=self._write(str(llm_request.config.system_instruction or "")))
        n_in = sum(len(str(p.text or "").split()) for p in parts)
        n_out = len(str(part.text or "").split()) + (5 if part.function_call else 0)
        yield LlmResponse(
            content=types.Content(role="model", parts=[part]),
            usage_metadata=types.GenerateContentResponseUsageMetadata(
                prompt_token_count=n_in, candidates_token_count=n_out, total_token_count=n_in + n_out
            ),
        )

    def _plan(self, question: str, results: list[str]) -> types.Part:
        if not results:
            topic = "revenue" if "revenue" in question.lower() else "headcount"
            return _call("search_docs", {"query": topic}, 0)
        if len(results) == 1 and "%" in question:
            pct = float(question.split("%")[0].split()[-1]) / 100
            return _call("calculator", {"expression": f"{_first_amount(results[0])} * {pct}"}, 1)
        result = results[1] if len(results) > 1 else "none"
        return types.Part(text=f"Result: {result}\nSource: {results[0]}")

    def _write(self, instruction: str) -> str:
        fields = dict(line.split(": ", 1) for line in instruction.splitlines() if line.startswith(("Result: ", "Source: ")))
        if fields.get("Result", "none") != "none":
            return f"The answer is {fields['Result']} USD (source: {fields.get('Source', '')})"
        return f"From the documents: {fields.get('Source', 'nothing found')}"


def _call(name: str, args: dict[str, Any], step: int) -> types.Part:
    return types.Part(function_call=types.FunctionCall(id=f"call_{name}_{step}", name=name, args=args))


def _first_amount(text: str) -> int:
    for token in text.replace(",", "").split():
        if token.isdigit() and len(token) > 4:
            return int(token)
    return 0


# --- Agents ------------------------------------------------------------------

researcher = LlmAgent(
    name="researcher",
    model=ScriptedLlm(model="scripted-planner", role="planner"),
    description="Finds facts in internal documents and does arithmetic on them.",
    instruction="You are a research assistant. Use tools to find facts, then report them.",
    tools=[search_docs, calculator],
    output_key="findings",
    disallow_transfer_to_parent=True,
    disallow_transfer_to_peers=True,
)

writer = LlmAgent(
    name="writer",
    model=ScriptedLlm(model="scripted-writer", role="writer"),
    description="Writes the final answer.",
    instruction="Write a one-sentence answer from these findings:\n{findings}",
    disallow_transfer_to_parent=True,
    disallow_transfer_to_peers=True,
)

research_pipeline = SequentialAgent(
    name="research_pipeline",
    description="Researches a question and writes the answer.",
    sub_agents=[researcher, writer],
)

root_agent = LlmAgent(
    name="coordinator",
    model=ScriptedLlm(model="scripted-coordinator", role="coordinator"),
    description="Routes questions to the right team.",
    instruction="Hand research questions to research_pipeline.",
    sub_agents=[research_pipeline],
)


# --- Running -----------------------------------------------------------------


async def run_async(question: str) -> str:
    runner = InMemoryRunner(agent=root_agent, app_name=APP_NAME)
    session = await runner.session_service.create_session(app_name=APP_NAME, user_id="user")
    message = types.Content(role="user", parts=[types.Part(text=question)])
    answer = ""
    async for event in runner.run_async(user_id="user", session_id=session.id, new_message=message):
        if event.author == "writer" and event.content and event.content.parts and event.content.parts[0].text:
            answer = event.content.parts[0].text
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
