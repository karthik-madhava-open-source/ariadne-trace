"""Reference LangGraph agent for Ariadne Trace.

A small research assistant: a planner model decides which tools to call, a
tool node runs them, and a writer model drafts the answer. The model is
scripted and deterministic, so the agent runs offline with no API key and every
run produces the same trace shape. It exists to exercise the ingest end to end.

Run it against a local collector::

    cargo run -p ariadne-trace-collector &
    uv run python -m reference_agent.agent "What is 17% of the 2025 revenue?"

Fault injection: set ``ARIADNE_FAULT`` to break one known step, so the reverse
trace and blame can be scored against a known root cause (see FAULTS).
"""

from __future__ import annotations

import json
import os
import sys
from typing import Annotated, Any, Sequence, TypedDict

from langchain_core.callbacks import CallbackManagerForLLMRun
from langchain_core.language_models.chat_models import BaseChatModel
from langchain_core.messages import AIMessage, BaseMessage, HumanMessage, SystemMessage, ToolMessage
from langchain_core.outputs import ChatGeneration, ChatResult
from langchain_core.tools import tool
from langgraph.graph import END, START, StateGraph
from langgraph.graph.message import add_messages
from langgraph.prebuilt import ToolNode

from ariadne_trace_langgraph import code_location, instrument

# --- Fault injection ---------------------------------------------------------

FAULTS = {
    # search_docs returns the headcount passage for a revenue query (bad retrieval).
    "wrong_doc": "tool:search_docs",
    # The planner model turns "17%" into 0.017 (wrong tool argument).
    "bad_percent": "llm:planner",
    # The router sends the run to the writer before the calculator has run (wrong route).
    "early_stop": "function:route_after_planner",
}


def _fault() -> str | None:
    fault = os.environ.get("ARIADNE_FAULT") or None
    if fault is not None and fault not in FAULTS:
        raise ValueError(f"unknown ARIADNE_FAULT {fault!r}; expected one of {sorted(FAULTS)}")
    return fault


# --- Tools -------------------------------------------------------------------

DOCS = {
    "revenue": "Annual report: 2025 revenue was 4,200,000 USD, up 12% on 2024.",
    "headcount": "HR summary: headcount at end of 2025 was 58.",
}


@tool
@code_location
def search_docs(query: str) -> str:
    """Search internal documents and return the best matching passage."""
    if _fault() == "wrong_doc" and "revenue" in query.lower():
        return DOCS["headcount"]
    for key, passage in DOCS.items():
        if key in query.lower():
            return passage
    return "No matching document."


@tool
@code_location
def calculator(expression: str) -> str:
    """Evaluate a basic arithmetic expression such as '4200000 * 0.17'."""
    allowed = set("0123456789.+-*/() ")
    if not set(expression) <= allowed:
        return "error: unsupported characters"
    return str(round(eval(expression, {"__builtins__": {}}), 2))  # noqa: S307 - input is filtered above


TOOLS = [search_docs, calculator]

# --- Scripted model ----------------------------------------------------------


class ScriptedChatModel(BaseChatModel):
    """Deterministic stand-in for a chat model.

    Planner role: first turn calls ``search_docs``; once a document is in the
    history and the question asks for a percentage, calls ``calculator``;
    otherwise stops calling tools. Writer role: summarises the tool results.
    """

    model_name: str = "scripted-planner"
    role: str = "planner"

    @property
    def _llm_type(self) -> str:
        return "scripted"

    @property
    def _identifying_params(self) -> dict[str, Any]:
        return {"model_name": self.model_name}

    def bind_tools(self, tools: Sequence[Any], **kwargs: Any) -> "ScriptedChatModel":
        return self

    def _generate(
        self,
        messages: list[BaseMessage],
        stop: list[str] | None = None,
        run_manager: CallbackManagerForLLMRun | None = None,
        **kwargs: Any,
    ) -> ChatResult:
        msg = self._plan(messages) if self.role == "planner" else self._write(messages)
        n_in = sum(len(str(m.content).split()) for m in messages)
        n_out = len(str(msg.content).split()) + 5 * len(msg.tool_calls)
        msg.usage_metadata = {"input_tokens": n_in, "output_tokens": n_out, "total_tokens": n_in + n_out}
        return ChatResult(generations=[ChatGeneration(message=msg)], llm_output={"model_name": self.model_name})

    def _plan(self, messages: list[BaseMessage]) -> AIMessage:
        question = next(str(m.content) for m in messages if isinstance(m, HumanMessage))
        tool_results = [m for m in messages if isinstance(m, ToolMessage)]
        step = len(tool_results)
        if step == 0:
            topic = "revenue" if "revenue" in question.lower() else "headcount"
            return AIMessage(content="", tool_calls=[_call("search_docs", {"query": topic}, step)])
        if step == 1 and "%" in question:
            pct = float(question.split("%")[0].split()[-1]) / (1000 if _fault() == "bad_percent" else 100)
            amount = _first_amount(str(tool_results[0].content))
            return AIMessage(content="", tool_calls=[_call("calculator", {"expression": f"{amount} * {pct}"}, step)])
        return AIMessage(content="I have what I need.")

    def _write(self, messages: list[BaseMessage]) -> AIMessage:
        results = [str(m.content) for m in messages if isinstance(m, ToolMessage)]
        if len(results) >= 2:
            return AIMessage(content=f"The answer is {results[-1]} USD (source: {results[0]})")
        return AIMessage(content=f"From the documents: {results[0] if results else 'nothing found'}")


def _call(name: str, args: dict[str, Any], step: int) -> dict[str, Any]:
    return {"name": name, "args": args, "id": f"call_{name}_{step}", "type": "tool_call"}


def _first_amount(text: str) -> int:
    for token in text.replace(",", "").split():
        if token.isdigit() and len(token) > 4:
            return int(token)
    return 0


# --- Graph -------------------------------------------------------------------


class State(TypedDict):
    messages: Annotated[list[BaseMessage], add_messages]


PLANNER = ScriptedChatModel(model_name="scripted-planner", role="planner").bind_tools(TOOLS)
WRITER = ScriptedChatModel(model_name="scripted-writer", role="writer")


@code_location
def planner(state: State) -> dict[str, Any]:
    system = SystemMessage(content="You are a research assistant. Use tools to find facts, then stop.")
    return {"messages": [PLANNER.invoke([system, *state["messages"]])]}


@code_location
def writer(state: State) -> dict[str, Any]:
    system = SystemMessage(content="Write a one-sentence answer from the tool results.")
    return {"messages": [WRITER.invoke([system, *state["messages"]])]}


@code_location
def route_after_planner(state: State) -> str:
    last = state["messages"][-1]
    if _fault() == "early_stop" and any(isinstance(m, ToolMessage) for m in state["messages"]):
        return "writer"
    return "tools" if isinstance(last, AIMessage) and last.tool_calls else "writer"


def build_graph():
    g = StateGraph(State)
    g.add_node("planner", planner)
    g.add_node("tools", ToolNode(TOOLS))
    g.add_node("writer", writer)
    g.add_edge(START, "planner")
    g.add_conditional_edges("planner", route_after_planner, {"tools": "tools", "writer": "writer"})
    g.add_edge("tools", "planner")
    g.add_edge("writer", END)
    return g.compile()


def run(question: str) -> str:
    graph = build_graph()
    result = graph.invoke({"messages": [HumanMessage(content=question)]})
    return str(result["messages"][-1].content)


def main(argv: list[str]) -> int:
    question = argv[1] if len(argv) > 1 else "What is 17% of the 2025 revenue?"
    provider = instrument(service_name="langgraph-reference-agent")
    try:
        answer = run(question)
    finally:
        provider.shutdown()
    print(json.dumps({"question": question, "answer": answer}))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
