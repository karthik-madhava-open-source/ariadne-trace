# Ariadne Trace: frequently asked questions

This page answers questions about the design and the build of Ariadne Trace. The answers are short. The [design spec](design-spec.md) gives the full data.

**To add a question:** Open an issue or a pull request that adds an entry below the correct topic. Keep the answer short. Add a link to the spec or to the code for more data. Some answers can change because of an upstream project, for example the OTel GenAI conventions. If this applies, write it in the answer.

## Contents

- [About the project](#about-the-project)
- [Telemetry concepts](#telemetry-concepts)
- [Design decisions](#design-decisions)

## About the project

### What does Ariadne Trace do?

It changes each run of an AI agent or agent swarm into two graphs:

- A **forward flow graph**: This graph puts runtime traces on top of a static map of the agent code. It shows what *can* occur and what *did* occur. Each part has a link to its file and line.
- A **reverse causal trace**: This graph starts at an output and goes back along the data-flow edges. It finds each step that had an effect on the output, gives a score to each step, and ranks the possible root causes.

### Why is the name Ariadne Trace?

In the Greek myth, Ariadne gives Theseus a thread. The thread shows him the way out of the labyrinth. The reverse causal trace does the same for an agent run. It follows the thread from a bad output, back through the steps, to the step that caused it.

The package name is `ariadne-trace`. The name `ariadne` is not available on PyPI, crates.io and npm.

### How is this different from other agent observability tools?

Tools such as Datadog, Honeycomb, Arize and Logfire ingest agent traces. They show the traces as timelines with evals for each span. They do not tell you which agent, tool call or prompt caused an incorrect answer. They also do not connect the runtime behavior to the source code. Ariadne Trace adds these parts: links to code, a causal graph and blame. Refer to [Landscape](design-spec.md#landscape) in the spec.

### How does Ariadne Trace relate to published research on failure attribution?

There is published work for each technique in Ariadne. The project cites this work and does not claim the techniques as new. The combination is new:

- Blame points to a file and a line.
- One ranked set contains the judge, spectrum and replay evidence.
- The replay has a statistical test and is safe with real tools.
- All of this uses standard OTel and OpenInference telemetry.

This is the most closely related work:

- [FAMAS](https://arxiv.org/html/2509.13782v1): spectrum-based blame across many runs of the same task.
- [AgenTracer](https://arxiv.org/abs/2509.03312): a trained 8B failure tracer. Counterfactual replay made its labels.
- [DoVer](https://arxiv.org/html/2512.06749v2) and [Causal Agent Replay](https://arxiv.org/pdf/2606.08275): intervention replay that tests a possible cause.
- [BLADE](https://arxiv.org/pdf/2610.18780): backward dependency trace with an LLM audit of each handoff.
- [AgentFlow](https://arxiv.org/pdf/2607.01640): a static agent dependency graph for five frameworks.

Blame is built: it uses the LLM judge, the spectrum, the rule scores and an optional handoff audit. The [benchmarks](benchmarks.md#ariadne-results) compare its accuracy with published methods. Replay is not built at this time. Thus, there are no measured results for replay. To see what Ariadne adds to each paper, refer to [Prior art](design-spec.md#prior-art) in the spec.

### Which frameworks have support?

Ariadne can ingest data from all agents that emit OpenTelemetry GenAI spans or OpenInference spans. There are first-class adapters for LangGraph/LangChain and Google ADK. The ADK adapter includes ADK 2 workflows, A2A remote agents and MCP toolsets ([details](google-adk.md)). Adapters for CrewAI, Microsoft Agent Framework, AG2, Claude Agent SDK and OpenAI Agents SDK are planned. The static analysis is for Python and TypeScript agents. Refer to [Framework adapters](design-spec.md#framework-adapters).

## Telemetry concepts

### What is OpenTelemetry (OTel)?

OpenTelemetry is an open standard that is not related to one vendor. Software uses it to emit telemetry (traces, metrics and logs). All compatible backends can read this telemetry.

- **Traces and spans.** A trace is the full path of one request. It contains spans. Each span is one unit of work, such as an LLM call or a tool call. A span has a start time, an end time, a parent span and attributes (key-value data).
- **GenAI conventions.** OTel defines standard span types and attribute names for agents, such as invoke agent, execute tool and chat. Their status is *Development*. Thus, the names can change.
- **Instrumentation.** Libraries such as OpenInference wrap frameworks such as LangGraph. Then the framework emits spans, and you do not change your code.

**Why this is important here:** OTel spans are the runtime evidence for the engine. The engine ingests the spans and normalizes them into one internal graph. It also connects each span to the source code. OTel does not do that.

### What is OpenInference?

[OpenInference](https://github.com/Arize-ai/openinference) is an open-source set of conventions and instrumentation libraries. Its function is to trace AI applications. Arize leads the project. OpenInference uses OpenTelemetry as its base.

- **Conventions.** OpenInference defines span kinds (LLM, CHAIN, AGENT, TOOL, RETRIEVER, EMBEDDING, RERANKER, GUARDRAIL). It also defines attribute names such as `llm.input_messages`, `llm.token_count.*` and `tool.parameters`.
- **Auto-instrumentors.** There are packages for LangChain/LangGraph, CrewAI, OpenAI Agents SDK, Claude Agent SDK, Google ADK, AutoGen and other frameworks. When you add one line, the framework emits spans.
- **Output.** The output is standard OTel traces. Thus, all OTel backends can receive them. Arize Phoenix is the native viewer.

### How is OpenInference different from the OTel GenAI conventions?

The two conventions describe the same things with different attribute names. OpenInference is older and more mature, and many projects use it. OTel GenAI is the official standard, but it is not final. An agent can emit one or the other. Thus, the ingest layer accepts the two conventions and normalizes them into one internal model.

### Do the standard instrumentors give all the data that the engine must have?

No. They emit model spans, tool spans and agent spans. But they rarely give the location in *your* code (file, function, line). They also do not emit the reads and writes of LangGraph state or memory. Each adapter wraps the instrumentor and adds this data. The forward graph uses the code locations. The reverse trace uses the state edges.

## Design decisions

### Why is the backend in Rust?

This is a rule of the project. All backend code (graph model, ingest, collector and analysis services) is in Rust. Python and TypeScript are only for the agent side: framework adapters and reference agents. The agents themselves run in these languages.

### Why is LangGraph first?

LangGraph has three advantages:

- It has an explicit graph structure (`StateGraph`, nodes and edges). This structure maps directly to the forward flow graph.
- It has a mature OpenInference instrumentor.
- It has checkpoints. With checkpoints, replay can resume in the middle of a run.

Thus, LangGraph is the best reference agent to prove the full model before we add other frameworks.

### Is spectrum blame the same as FAMAS?

The idea is the same. [FAMAS](https://arxiv.org/html/2509.13782v1) runs a task many times. It gives a higher score to the steps that occur more frequently in failed runs. In Ariadne, this is one of three signals and not the verdict. Spectrum and the LLM judge make a short list of suspects. Then counterfactual replay confirms the top 3. Ariadne matches steps across runs by a signature that includes the static code node. Thus, a suspect step points to source code, and not only to a step index in a log.

### How is the flip test different from DoVer and Causal Agent Replay?

All three methods change one step and replay the remaining steps. Then they examine if the outcome changes.

- [DoVer](https://arxiv.org/html/2512.06749v2) replays 3 times. It accepts a hypothesis if 2 of 3 replays agree.
- [Causal Agent Replay](https://arxiv.org/pdf/2606.08275) samples a step many times. It reports intervals and Shapley credit in a research harness.
- Ariadne does 8 baseline replays and 8 perturbed replays. It credits a cause only if Fisher's exact test gives p < 0.05.

Ariadne also adds the parts that are necessary for production: cassettes, a side-effect policy for each tool, a sandbox, and a capture gateway for external agents. The judge and the spectrum find the steps to replay. This keeps the cost in limits.

### How does the reverse trace compare with BLADE?

The two methods go back from the failure along the dependencies between steps. In [BLADE](https://arxiv.org/pdf/2610.18780), an LLM audits each handoff. BLADE gets 57.6% step accuracy across 1,228 runs. Ariadne makes the path from explicit IDs and text overlap, which its adapters record. Ariadne confirms suspects by replay, and not only by an audit. It also connects each step to code. [EMFA](https://arxiv.org/pdf/2610.11600) uses a similar backward method.

### Why not use only a trained tracer such as AgenTracer?

[AgenTracer](https://arxiv.org/abs/2509.03312) shows that a small trained model can find the failed step. It does this better than frontier judges that use only a prompt. The judges in Ariadne are plugins that can use any model. Thus, such a tracer can be a judge in Ariadne, but it does not replace the engine. A judge gives only an opinion. Ariadne also tests the top suspects by replay and points the result to a file and a line.

### How does the forward graph relate to AgentFlow?

[AgentFlow](https://arxiv.org/pdf/2607.01640) makes a static Agent Dependency Graph from source code for five frameworks. It has no runtime data. The static pass in Ariadne does similar work. Then Ariadne puts runtime spans on top of the static graph. This shows hot paths, untested paths and runtime-only nodes. Blame uses the same graph. At this time, AgentFlow has support for more frameworks. The recognizers in Ariadne are for LangGraph and Google ADK.

### What is the build order?

1. Core graph model and span ingest (OTel GenAI and OpenInference). A LangGraph reference agent has full instrumentation.
2. Forward flow graph. The static pass uses tree-sitter and SCIP. The engine merges the result with runtime spans and reports match precision and recall.
3. Reverse trace and blame. This step includes the data-flow causal path, the scores for each step, and blame from the LLM judge and the spectrum. TraceElephant is the benchmark.
4. Record and replay (cassettes, tool policy, counterfactual flip test). After that, the suite runner and self-hosting on Google Cloud.

### How does Ariadne know that a replay flip is real and is not noise from the replay?

There are three protections. All are in the [record and replay design](design-spec.md#record-and-replay-harness).

1. **Restoration check.** Before a live rerun, Ariadne replays the recorded output of the step from the cassette. The replay must make each recorded request and the recorded final output again, with no differences. If it does not, the step gets no replay blame.
2. **Placebo arm.** Ariadne puts the recorded output back through the same injection path, and the remaining steps run live. Ariadne measures the flip against this arm, and not against a new run. This is the [ReplayRCA](https://arxiv.org/pdf/2610.41025) control.
3. **Resample arm.** Ariadne gets a new output for the step from the same model, as in [Causal Agent Replay](https://arxiv.org/pdf/2606.08275). This shows if the fault is systematic or if the output was only an unlucky sample.
