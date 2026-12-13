# Ariadne Trace: frequently asked questions

Answers to questions that have come up while designing and building Ariadne Trace. The [design spec](design-spec.md) has the full detail; this page is the short version.

**Adding a question:** open an issue or a pull request that adds an entry under the right topic. Keep answers short, link to the spec or code for depth, and note when an answer depends on something still changing upstream (for example the OTel GenAI conventions).

## Contents

- [About the project](#about-the-project)
- [Telemetry concepts](#telemetry-concepts)
- [Design decisions](#design-decisions)

## About the project

### What does Ariadne Trace do?

It turns every run of an AI agent or agent swarm into two graphs:

- A **forward flow graph**: a static map of the agent's code overlaid with runtime traces, so you can see what *can* happen and what *did* happen, linked to file and line.
- A **reverse causal trace**: starting from any output, it walks back along data-flow edges to every step that influenced it, scores each step, and ranks the likely root causes.

### Why is it called Ariadne Trace?

In the Greek myth, Ariadne gives Theseus a thread so he can find his way back out of the labyrinth. The reverse causal trace does the same for an agent run: it follows the thread from a bad output back through the maze of steps to the one that caused it.

The packages are published as `ariadne-trace`, because the plain name `ariadne` is already taken on PyPI, crates.io and npm.

### How is this different from existing agent observability tools?

Tools such as Datadog, Honeycomb, Arize and Logfire already ingest agent traces and show them as timelines with span-level evals. They don't tell you which agent, tool call or prompt was responsible for a wrong answer, and they don't connect runtime behaviour back to the source code that produced it. Ariadne Trace adds those parts: code linkage, a causal graph, and blame. See [Landscape](design-spec.md#landscape) in the spec.

### Which frameworks are supported?

Any agent that emits OpenTelemetry GenAI or OpenInference spans can be ingested. First-class adapters exist for LangGraph/LangChain and Google ADK ([details](google-adk.md)); CrewAI, Microsoft Agent Framework, AG2, Claude Agent SDK and OpenAI Agents SDK are planned. Static analysis covers Python and TypeScript agents. See [Framework adapters](design-spec.md#framework-adapters).

## Telemetry concepts

### What is OpenTelemetry (OTel)?

OpenTelemetry is an open, vendor-neutral standard for emitting telemetry (traces, metrics and logs) from software. Any compatible backend can read it.

- **Traces and spans.** A trace is one request's whole journey, made of spans. Each span is one unit of work, such as an LLM call or a tool call. A span has a start and end time, a parent span, and attributes (key-value data).
- **GenAI conventions.** OTel is defining standard span types and attribute names for agents, such as invoke agent, execute tool and chat. These are still in *Development* status, so names may change.
- **Instrumentation.** Libraries such as OpenInference wrap frameworks like LangGraph so spans are emitted without changing your code.

**Why it matters here:** OTel spans are the engine's runtime evidence. We ingest them, normalise them into one internal graph, and link each span back to source code, which OTel doesn't do on its own.

### What is OpenInference?

[OpenInference](https://github.com/Arize-ai/openinference) is an open-source set of conventions and instrumentation libraries for tracing AI applications, led by Arize and built on top of OpenTelemetry.

- **Conventions.** It defines span kinds (LLM, CHAIN, AGENT, TOOL, RETRIEVER, EMBEDDING, RERANKER, GUARDRAIL) and attribute names such as `llm.input_messages`, `llm.token_count.*` and `tool.parameters`.
- **Auto-instrumentors.** Drop-in packages exist for LangChain/LangGraph, CrewAI, OpenAI Agents SDK, Claude Agent SDK, Google ADK, AutoGen and more. Adding one line makes the framework emit spans.
- **Output.** Standard OTel traces, so any OTel backend can receive them. Arize Phoenix is its native viewer.

### How is OpenInference different from the OTel GenAI conventions?

Both describe the same things with different attribute names. OpenInference is older, more mature and widely adopted. OTel GenAI is the official standard and is still being finalised. Because agents in the wild emit either one, the ingest layer accepts both and normalises them into a single internal model.

### Do the stock instrumentors give you everything the engine needs?

No. They emit model, tool and agent spans, but rarely the location in *your* code (file, function, line), and they don't emit LangGraph state or memory reads and writes. Each adapter wraps the instrumentor and adds those: code locations for the forward graph, and state edges for the reverse trace.

## Design decisions

### Why is the backend written in Rust?

It's a project rule: all backend code (graph model, ingest, collector and analysis services) is Rust. Python and TypeScript are used only on the agent side, for framework adapters and reference agents, because that's where the agents themselves run.

### Why LangGraph first?

LangGraph has an explicit graph structure (`StateGraph`, nodes and edges) that maps cleanly onto the forward flow graph, a mature OpenInference instrumentor, and checkpoints that let replay resume mid-run. That makes it the best reference agent for proving the model end to end before adding other frameworks.

### What's the build order?

1. Core graph model and span ingest (OTel GenAI and OpenInference), with a LangGraph reference agent instrumented end to end.
2. Forward flow graph: static pass with tree-sitter and SCIP, merged with runtime spans, with match precision and recall reported.
3. Reverse trace and blame: data-flow causal path, per-step scores, and LLM-judge plus spectrum blame, benchmarked on TraceElephant.
4. Record and replay (cassettes, tool policy, counterfactual flip test), then the suite runner and self-hosting on Google Cloud.

### How does Ariadne know a replay flip is real and not noise from the replay itself?

Three guards, all in the [record and replay design](design-spec.md#record-and-replay-harness). First, a restoration check: before any live rerun, the step's recorded output is replayed from the cassette and must rebuild every recorded request and the recorded final output exactly, or the step gets no replay blame. Second, a placebo arm: the recorded output is pushed back in through the same injection path and the rest runs live, so the flip is measured against that, not against a fresh run (the [ReplayRCA](https://arxiv.org/pdf/2610.41025) control). Third, a resample arm re-draws the step from the same model, as in [Causal Agent Replay](https://arxiv.org/pdf/2606.08275), which tells a systematic fault apart from an unlucky draw.
