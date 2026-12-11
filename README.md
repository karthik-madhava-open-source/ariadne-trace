# agent-evaluator

An evaluation engine for AI agents and agent swarms. It turns every run into two graphs:

- **Forward flow graph**: a static code map (tree-sitter + SCIP) overlaid with runtime OpenTelemetry traces, so you see what *can* happen and what *did* happen, linked to file and line.
- **Reverse causal trace**: from any output, walk back along data-flow edges to every step that influenced it, score each step, and rank the likely root causes using an LLM judge, spectrum-based fault localisation, and counterfactual replay.

A record-and-replay harness stores every model/tool call in cassettes so a suspect step can be changed and the run replayed to test whether the outcome flips.

Ingest accepts OTel GenAI and OpenInference spans, with adapters for LangGraph (first), CrewAI, Microsoft Agent Framework, Claude Agent SDK, OpenAI Agents SDK and Google ADK. Static analysis targets Python and TypeScript agents. The backend is written in **Rust**, and the engine is self-hosted in your own Google Cloud project or a private environment.

Status: planning. Design spec lives outside this repo; implementation starts with the core graph model and span ingest.
