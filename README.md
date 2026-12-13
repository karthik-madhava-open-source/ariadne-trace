# Ariadne Trace

**Find the step that broke your agent.**

In the myth, Ariadne gave Theseus a thread so he could find his way back out of the labyrinth. Ariadne Trace does the same for AI agents and agent swarms: when a run ends in a wrong answer, it follows the thread back through every model call, tool call and hand-off to the step that caused it.

Every run becomes two graphs:

- **Forward flow graph**: a static code map (tree-sitter + SCIP) overlaid with runtime OpenTelemetry traces, so you see what *can* happen and what *did* happen, linked to file and line.
- **Reverse causal trace**: from any output, walk back along data-flow edges to every step that influenced it, score each step, and rank the likely root causes using an LLM judge, spectrum-based fault localisation, and counterfactual replay.

A record-and-replay harness stores every model/tool call in cassettes so a suspect step can be changed and the run replayed to test whether the outcome flips.

Ingest accepts OTel GenAI and OpenInference spans, with adapters for LangGraph (first), CrewAI, Microsoft Agent Framework, Claude Agent SDK, OpenAI Agents SDK and Google ADK. Static analysis targets Python and TypeScript agents. The backend is written in **Rust**, and Ariadne Trace is self-hosted in your own Google Cloud project or a private environment.

## Name

The project is **Ariadne Trace**, called **Ariadne** for short. The package name is `ariadne-trace`. Nothing is published to a package registry yet.

## Status

Early development. The [design spec](docs/design-spec.md) describes the full system. Implementation starts with the core graph model and span ingest.
