# Ariadne Trace — design spec

Dec 11, 2026 · Karthik Madhava

> This is an export of the [design spec doc](https://claude.ai/artifact/XFr3xcXaL4S5EFb6TiigKC) from 2026-12-11, in the Simplified Technical English text of 2026-12-23. The doc is the source of truth. When it changes, export it again.

## Summary

Ariadne Trace (short name: Ariadne) is an evaluation engine. It changes the runs of an AI agent or agent swarm into two graphs. The forward flow graph shows how code and control move. The reverse trace graph goes back from one output to each step that caused it. The engine gives a score to each step on that reverse path. It also gives the step that is the most likely cause of a bad output.

**Problem.** Agent observability tools show a timeline of spans. They do not tell you which agent, tool call or prompt caused an incorrect answer. They also do not connect the runtime behavior to the source code.

**Goals**

- Make a forward graph for any agent, internal or external. To do this, merge a static code map with runtime traces.
- For any output, give its causal path, a ranked root-cause verdict, and a score for each step.
- Operate with any framework through OpenTelemetry. Supply first-class adapters for LangGraph/LangChain, CrewAI, Microsoft Agent Framework (the successor of AutoGen), AG2, Claude Agent SDK, OpenAI Agents SDK and Google ADK (Gemini).
- Operate as an evaluation engine: batch runs against test suites, and regression comparison between agent versions. The user hosts the engine in their own Google Cloud project or in a private non-cloud environment.

**Non-goals (v1)**

- To repair the agent automatically.
- To replace a general APM or log platform.
- Static analysis of languages other than Python and TypeScript.

## Landscape

The telemetry layer is mostly complete, and its standards become stable. Causal attribution and links to code are not solved. This engine fills that gap.

| Area | Status today | What we use again or add |
| --- | --- | --- |
| [OTel GenAI agent spans](https://raw.githubusercontent.com/open-telemetry/semantic-conventions-genai/main/docs/gen-ai/gen-ai-agent-spans.md) | Status: Development. Defines spans for create agent, invoke agent, invoke workflow, plan and execute tool | Primary ingest schema |
| [OpenInference](https://raw.githubusercontent.com/Arize-ai/openinference/main/README.md) | Auto-instrumentors for CrewAI, Google ADK, Google GenAI, Claude Agent SDK, OpenAI Agents SDK, AutoGen AgentChat, LangChain | Second ingest schema. The adapters wrap these instrumentors |
| Vendor tools (Datadog, Honeycomb, Arize, Logfire) | Ingest OTel GenAI or OpenInference traces. Show timelines and evals for each span | We add links to code, a causal graph and blame |
| [Who&When benchmark](https://arxiv.org/pdf/2505.00212v3) | 184 failure logs from 127 systems. AG2 generated 126 of them. Contains agent outputs only, with no inputs and no environments that can run | Judge-only baseline. It cannot test data-flow edges or replay |
| [MP-Bench](https://arxiv.org/html/2603.25001v1) | Says that a failure can have more than one valid root cause | Blame gives a ranked set. Ranking metrics (nDCG) measure it |
| [TraceElephant](https://arxiv.org/html/2604.22708) | Full execution traces and environments that you can reproduce. Full traces improve attribution by a maximum of 76.5% | Primary blame benchmark |

The OTel conventions have the status Development. Thus, attribute names can change. The ingest layer normalizes the two schemas into one internal model.

## Prior art

There is published work for each technique that Ariadne uses. The combination is new: the techniques operate together on standard telemetry, connect to source code, and get verification by intervention. The table gives the most closely related work for each part and what Ariadne adds. Blame is built: the judge, the spectrum, the rule scores and an optional handoff audit. For its measured results, refer to the [benchmarks](benchmarks.md#ariadne-results). Replay and the capture gateway are not built at this time. Thus, for these two parts, the "adds" column describes the design and not measured results.

| Work | What it does | What Ariadne adds |
| --- | --- | --- |
| [FAMAS](https://arxiv.org/html/2509.13782v1) (Sep 2025) | Spectrum-based blame. Runs a task k times and gives a score to agent-action-state triples with a suspiciousness formula. 29.4% step accuracy on Who&When | Uses the spectrum as one of three signals, and not as the verdict. The spectrum makes a short list of suspects. The judge does a cross-check, and replay confirms them. A signature with the static node matches steps across runs. Thus, a suspect step points to a file and a line |
| [AgenTracer](https://arxiv.org/abs/2509.03312) (Sep 2025, ICLR 2026) | Makes failure labels with counterfactual replay and fault injection. Then trains an 8B tracer that is better than frontier judges by a maximum of 18% | Does counterfactual replay at evaluation time on the agent of the user, and not only offline to make training labels. Operates on real tools through the side-effect policy for each tool. Judges are plugins that can use any model. Thus, a trained tracer such as AgenTracer can be a judge and is not a competitor |
| [DoVer](https://arxiv.org/html/2512.06749v2) (Microsoft, Dec 2025) | Makes a failure hypothesis, edits an orchestrator message and replays 3 times. Then labels the hypothesis as validated or refuted | Replaces the 2-of-3 rule with a statistical flip test (8 baseline and 8 perturbed reruns, Fisher's exact test, effect size and interval). Perturbs any step type (tool, model, handoff, memory). Replays outside a benchmark through cassettes and the capture gateway |
| [Causal Agent Replay](https://arxiv.org/pdf/2606.08275) (Jun 2026) | Uses a run as a structural causal model. Resamples step k, reruns K times, and reports Wilson and bootstrap intervals and Shapley credit | Uses the same intervention idea for production agents. Ingests OTel and OpenInference and does not use a custom harness. Has a sandbox with a side-effect policy for each tool. The judge and spectrum signals select the steps to replay. Verdicts have links to code |
| [BLADE](https://arxiv.org/pdf/2610.18780) (Oct 2026) | Finds the dependencies back from the failure. An LLM audits each handoff (misinterpretation, unverified adoption, propagation). 57.6% step accuracy across 1,228 runs | Makes the backward path from explicit IDs and text overlap that the adapters record. Thus, it operates on standard telemetry. Confirms suspects by replay and not only by an LLM audit. Points each suspect to source code |
| [AgentFlow](https://arxiv.org/pdf/2607.01640) (Jul 2026) | Static Agent Dependency Graph for OpenAI Agents SDK, LangGraph, CrewAI, LlamaIndex and Semantic Kernel (143 constructs). No runtime traces | Puts runtime spans on top of the static graph. Thus, it shows hot paths, untested paths and runtime-only nodes. Uses the merged graph for blame. AgentFlow has support for more frameworks today. The recognizers in Ariadne are for LangGraph and Google ADK |

Ariadne reports on these benchmarks: [Who&When](https://arxiv.org/abs/2505.00212), [TraceElephant](https://arxiv.org/html/2604.22708) and [MP-Bench](https://arxiv.org/html/2603.25001v1). Refer to [Landscape](#landscape) and [Validation of the engine](#evaluation-and-scoring-engine). Two more methods are closely related. [EMFA](https://arxiv.org/pdf/2610.11600) is similar to BLADE. It uses a backward information graph with propagation that an LLM annotates, and it gets 50% step accuracy. [ReplayRCA](https://arxiv.org/pdf/2610.41025) is similar to Causal Agent Replay. It uses replay with a placebo control.

## Architecture

Source code and runtime spans are the two evidence streams. They feed one graph builder. All analyses read the same graph store.

> _Diagram: engine architecture · 11 components. Not exported; refer to the [source doc](https://claude.ai/artifact/XFr3xcXaL4S5EFb6TiigKC)._

The suite runner drives the agent. The blame engine can run the agent again with one step changed (dashed line). This tests if that step caused the output.

## Forward flow graph

The forward graph is the static code map with runtime traces on top of it. Static analysis shows what *can* occur. Traces show what *did* occur. One picture shows the two. The static part is almost the same as the Agent Dependency Graph of [AgentFlow](https://arxiv.org/pdf/2607.01640). Ariadne adds the runtime overlay.

**Static pass (no execution)**

1. Parse the source with tree-sitter (Python, TypeScript). This finds agent constructs quickly at syntax level.
2. Resolve the call graph with a type-aware indexer. Use scip-python (Pyright) for Python and scip-typescript (TypeScript compiler API) for TS. The indexer cannot resolve some calls, such as dynamic dispatch, decorators and getattr. These calls become low-confidence may-call edges.
3. Find agent constructs with framework recognizers:
    - LangGraph `StateGraph` nodes and edges
    - CrewAI `Agent`/`Task`/`Crew`
    - AutoGen agents and group chats
    - ADK `Agent` and sub-agents
    - `@tool` / `function_tool` decorators, system prompts and handoff targets
4. Emit typed nodes (agent, tool, prompt, router, function) and edges (calls, hands off to, may route to). Tag each one with its file and line.

**Runtime pass (execution)**

1. Run the agent with OTel on. Use the adapter of the framework.
2. Collect spans: agent invocations, LLM calls, tool executions, handoffs, retrieval, memory reads and writes.
3. Record the full inputs and outputs of each span. Also record the code location of the user (`code.file.path`, `code.function.name`, `code.line.number`). The adapter wraps each tool, agent and graph-node function to add this location. Standard instrumentors rarely emit it, or they point to framework code.

**Merge**

- Match each span to a static node. First use the tool-call ID and the registered name (agent, tool, graph node). Then use the code location from the adapter. Then use a fuzzy signature match. Report the match precision and recall for each reference agent.
- If no run hits a static node, mark it as a *dead or untested path*.
- If a span has no static match (dynamic tools, generated code, remote agents), it becomes a *runtime-only* node.
- Edges contain counts and times for many runs. Thus, the graph shows hot paths and rare branches.

## Reverse trace

The reverse trace starts at one output. It gives the subgraph of each step that had an effect on the output. Then it ranks the steps that are the most likely causes of a bad result, and gives a score to each step on the path.

**1. Causal path.** Start at the output node and go back along *data-flow* edges. Do not use only the span tree. A data-flow edge exists when the input of a step contains content that an earlier step produced. Examples are a tool result in a prompt, a message in a handoff, and a memory read of an earlier write.

The engine finds these edges in a fixed sequence:

1. Explicit IDs (tool-call, message and handoff IDs).
2. Exact text overlap or n-gram (MinHash) text overlap.
3. Embedding similarity. This gives only a flagged low-confidence edge, and blame ignores it unless other evidence confirms it.

Instrumentors do not emit the reads and writes of LangGraph state or memory. Thus, the adapters derive those edges from checkpointer diffs and callbacks. We measure edge precision against hand-labelled runs. The engine prunes steps that ran but fed nothing into the output. This removes swarm messages that did not get to the output. [BLADE](https://arxiv.org/pdf/2610.18780) and [EMFA](https://arxiv.org/pdf/2610.11600) also go back along dependencies from the failure.

**2. Blame / root cause.** Three signals make a ranked list of suspect steps:

- *Judge*: An LLM judge reads the causal path in sequence. It gives the first step where the trajectory became incorrect. It has a step-by-step mode and an all-at-once mode, as in the Who&When baselines. [AgenTracer](https://arxiv.org/abs/2509.03312) shows that a small trained tracer can be better than frontier judges that use only a prompt.
- *Spectrum*: The engine compares many runs of the same task. Steps that occur more frequently in failed runs than in passed runs get a higher score. This is spectrum-based fault localization, as in [FAMAS](https://arxiv.org/html/2509.13782v1). A canonical signature matches steps across runs: agent, step kind, tool or static node, and occurrence index in the turn of the agent.
- *Counterfactual replay*: For the top suspects, the engine replaces the output of the step with a corrected or alternative output. Then it replays the downstream steps and tests if the final output flips (refer to Record and replay harness). This is the strongest evidence and has the highest cost. Thus, it runs only on the top 3. [DoVer](https://arxiv.org/html/2512.06749v2) and [Causal Agent Replay](https://arxiv.org/pdf/2606.08275) use the same intervention idea. Refer to [Prior art](#prior-art).

One failure can have more than one valid cause. Thus, the result is a ranked set with confidence, and not one verdict.

**3. Scores for each step.** Each node on the causal path gets scores from pluggable evaluators. The scores are for correct tool arguments, tool success, faithfulness of an LLM output to its inputs, obedience to instructions, correct handoffs, cost and latency. The scores roll up to agent level and run level.

## Record and replay harness

Replay runs an agent again with the output of one step changed. All the steps before that step stay the same. A statistical test then tells if the final result changed.

**Recording.** Each run keeps each model, tool, MCP and A2A request and response in a cassette in object storage. The keys are the step signature and the call sequence. Internal agents record through the adapter. External agents record through the capture gateway.

**Replay contract**

| Part of the run | What replay does |
| --- | --- |
| Before step k | The cassette supplies it. Thus, the prefix is exactly the same |
| Step k | The perturbation replaces its recorded output |
| After step k, model calls | Live |
| After step k, tool calls | Policy for each tool (below) |

Resume point: LangGraph resumes from its checkpoint at step k. The other frameworks start from the beginning, and the cassette supplies each call before step k.

**Tool policy** (you declare it for each tool in the config)

- Read-only and deterministic: Replay calls the tool live in the sandbox.
- With side effects (email, payments, writes): Replay never calls the tool. If the request is exactly the same, replay returns the recorded response. If not, it returns a simulated response that agrees with the schema, and flags it.
- Not declared: Replay uses the policy for tools with side effects.

**Perturbation source**, for each suspect step:

1. Corrected output: A judge model writes the output of the step again and removes the suspected error.
2. Reference output: This comes from the golden trajectory of the suite, if there is one.
3. Ablation: Replay removes the contribution of the step (for example, with an empty tool result). This tests if the contribution was necessary.
4. Resample: For each rerun, the same model makes the output of the step again. It uses the recorded input, the recorded sampling settings and a new seed, as in [Causal Agent Replay](https://arxiv.org/pdf/2606.08275). This asks if *this* output caused the failure, or if any possible output of the step would cause it. For tool steps, resample is a live call if the tool policy permits it. Tools with side effects have no resample arm.

**Restoration check.** This check occurs before we trust a flip. Each replay at step k first runs one time with the *recorded* output of step k injected. The cassette supplies all later calls, and thus there is no model cost. The replay must make each recorded request again exactly (canonical request hash, same call sequence). It must end with the recorded final output.

If the replay diverges, the harness changed the run, and not the agent. Then the engine does these steps:

- It logs the first different call and a field diff.
- It marks the step as `not_restorable`.
- It uses only the judge and the spectrum for the blame of that step.

A restoration failure is also a bug report for the harness. Thus, we record the rate for each framework adapter.

**Placebo arm.** The control for the flip test is a placebo replay. The harness injects the recorded output of step k through the same resume and injection path as the perturbation. All steps after k run live, M times. The engine compares with the placebo, and not with a replay from the start. This cancels the effects of the replay mechanism (checkpoint resume, state that was serialized again, a cold prompt cache), as in [ReplayRCA](https://arxiv.org/pdf/2610.41025).

The placebo pass rate also tests if the failure occurs again. The recorded run failed. If the placebo passes in more than a set part of the reruns (default 25%), the failure is flaky from step k. Then the engine marks the step as `not_reproducible`. It does not credit or clear the step.

**Flip test.** Each perturbation arm and the placebo arm run M times (default 8). The engine credits a step as a cause only when all these conditions are true:

- The restoration check passed.
- The failure occurs again with the placebo.
- The perturbed pass rate is significantly higher than the placebo pass rate. The test is a one-sided Fisher's exact test, p < 0.05, with Holm correction across the suspects and arms of one failed run.

This is more strict than the 2-of-3 replays of [DoVer](https://arxiv.org/html/2512.06749v2). It agrees with the repeated samples of [Causal Agent Replay](https://arxiv.org/pdf/2606.08275). The effect is the pass-rate difference, perturbed minus placebo. The report includes a Newcombe (Wilson-based) 95% interval. Each suite run has a replay cost cap.

The corrected arm and the resample arm together show a difference between two kinds of fault:

| Corrected flips | Resample flips | Verdict | Meaning |
| --- | --- | --- | --- |
| Yes | No | `cause` | Systematic fault at step k. The prompt, tool, code or input causes the step to fail most times that it runs |
| Yes | Yes | `cause_stochastic` | Unlucky sample. Usually the step is correct. Retries, a vote or a lower temperature would help |
| No | Yes | `cause_stochastic` | The same, but the correction from the judge did not find the real fault. The resample is the evidence |
| No | No | `not_cause` | A change to step k does not repair the run |

The other verdicts are:

- `not_restorable`: the restoration check failed.
- `not_reproducible`: the placebo passes too frequently.
- `inconclusive`: the budget ended before M reruns for each arm.

Each verdict keeps the pass counts of the arms, the p-values and the restoration diff. Thus, a reader can examine the decision.

**External agents.** You cannot stop a black-box agent in the middle of a run. Replay is possible only if two conditions are true. The calls of the agent must go through the capture gateway, and you must be able to start the agent again on the same task. Then the gateway supplies the cassette to step k and injects the perturbation. If not, replay is off, and blame uses only the judge and the spectrum.

**Known limits.** Hidden non-determinism (clock, random values) and live external state are limits. The restoration check finds the first type before a live rerun. The placebo arm absorbs the remaining effects. When a perturbed request is different, the cassette can have no response for it. The engine logs these misses, and they decrease the confidence of that replay.

## Framework adapters

Each adapter has two functions. A static recognizer finds agent constructs in the source. A runtime hook emits spans in our normalized schema. If there is an OpenInference instrumentor, the runtime hook wraps it and does not implement it again.

| Framework | Runtime source | What the static recognizer finds | Swarm edges captured |
| --- | --- | --- | --- |
| Any (agnostic) | OTel GenAI or OpenInference spans over OTLP | Generic call graph only | `invoke_agent` parent/child |
| LangGraph / LangChain | OpenInference LangChain instrumentor + LangGraph callbacks | `StateGraph`, `add_node`, `add_edge`, conditional edges | Graph node transitions, state keys read and written |
| CrewAI | OpenInference CrewAI instrumentor | `Agent`, `Task`, `Crew`, `Flow`, process type | Task delegation, agent-to-agent |
| Microsoft Agent Framework / AutoGen 0.4 | The built-in OTel tracing of Agent Framework. OpenInference AgentChat instrumentor for existing AutoGen agents | Agents, `GroupChat`, team classes, workflow executors and edges | Turn sequence, speaker selection |
| Claude Agent SDK | OpenInference Claude Agent SDK instrumentor + SDK hooks | `query()`, client sessions, tool and MCP server definitions, subagents | Subagent spawns, tool use |
| OpenAI Agents SDK | OpenInference OpenAI Agents instrumentor / trace processor | `Agent`, `handoffs`, `function_tool`, guardrails | Handoffs, guardrail trips |
| Google ADK (Gemini) | OpenInference Google ADK instrumentor. Google GenAI for direct Gemini calls | `Agent`, `sub_agents`, `SequentialAgent`/`ParallelAgent`/`LoopAgent`, tools | Sub-agent transfer, A2A calls |

AutoGen is in maintenance mode. Microsoft Agent Framework 1.0 (April 2026) is its successor. AG2 is the community fork, and it gets its own adapter in Phase 3. W3C trace context connects remote agents (A2A, MCP servers, HTTP). If the remote side has no instrumentation, it shows as one opaque node with its inputs and outputs.

## Graph data model

One property graph contains the static nodes, the runtime steps and the evaluation results. Thus, the forward graph, the reverse trace and the scores are all queries on the same data.

**Nodes**

| Node type | Key fields |
| --- | --- |
| `CodeUnit` | id, kind (function, class, module), file, line range, language |
| `AgentDef` | id, name, framework, system prompt hash, model, code unit |
| `ToolDef` | id, name, schema, code unit |
| `Run` | id, agent version (git SHA), task id, input, final output, pass/fail |
| `Step` | id, run id, kind (llm, tool, handoff, retrieval, memory, guardrail), agent, input, output, tokens, cost, latency, span ids |
| `Score` | id, step or run id, evaluator, value, rationale |
| `Verdict` | id, run id, ranked suspect steps with confidence and evidence |

**Edges**

- Static: `CALLS`, `MAY_HANDOFF_TO`, `MAY_ROUTE_TO`, `USES_TOOL`, `DEFINED_IN`
- Runtime: `PARENT_OF` (span tree), `FOLLOWS` (time sequence), `FEEDS` (data flow, with match method and confidence), `INSTANCE_OF` (step to static node)

**Storage.** Raw spans go to an OTLP collector. The engine keeps them as Parquet in object storage (Google Cloud Storage, or an S3-compatible store in private environments). The graph is in a store that can hold graphs. We recommend that you start with Postgres with recursive CTEs (Cloud SQL on Google Cloud, self-managed Postgres in private environments). Move to a dedicated graph database only if reverse-trace queries become slow. Embeddings for content matches use pgvector in the same Postgres.

## Deployment environments

The engine is one portable core. It runs fully in the boundary of the user: their own Google Cloud project or a private non-cloud environment. Agent data, prompts and traces stay in that boundary. There is no control plane that a vendor hosts. The one exception is an external judge API. The user approves it for each project. Then the step content for the judge goes out of the boundary.

> _Diagram: deployment boundary · internal and external agents. Not exported; refer to the [source doc](https://claude.ai/artifact/XFr3xcXaL4S5EFb6TiigKC)._

An internal agent reports through its adapter. An external agent exports spans, or it routes its calls through the capture gateway. The gateway sends the calls to the real model hosts and tool hosts.

**Internal and external agents**

|  | Internal agent | External agent |
| --- | --- | --- |
| Definition | The engine can read the source code | Third-party or remote agent. No access to the source |
| Static pass | Full | Not done |
| Runtime capture | Framework adapter, in process | OTLP export if the agent emits it. If not, the capture gateway |
| Forward graph | Static and runtime merged | Runtime only. The engine infers agents, tools and handoffs from the traffic |
| Blame | Judge, spectrum, replay | Judge and spectrum. Replay only if you can run the agent again with recorded tool outputs |
| Verdict points to | File, line, step, agent | Step and agent |

**Capture of an external agent** (best method first)

1. **OTLP export.** The agent or its vendor sends OTel GenAI or OpenInference spans to the collector of the engine. mTLS or a token authenticates the sender.
2. **Capture gateway.** The model, tool, MCP and A2A calls of the agent go through the proxy of the engine. The proxy records each request and response as a step. For HTTP model calls and tool calls, the only change on the agent side is a base URL. The gateway cannot see MCP servers over stdio, local tools (code execution, file system) or hard-coded endpoints. It has explicit support for streamed (SSE) responses. It is also the record/replay proxy.
3. **Input and output only.** The engine sees only task inputs and final outputs. It gives scores to outputs and compares runs, but it cannot make an internal graph.

**Host modes**

| Component | Google Cloud (project of the user) | Private, non-cloud |
| --- | --- | --- |
| Package | Terraform module + container images | Helm chart for Kubernetes. Docker Compose for one host |
| Compute | Cloud Run. GKE for large swarms | Kubernetes or VMs |
| Span collector | OpenTelemetry Collector on Cloud Run | OpenTelemetry Collector |
| Object storage | Cloud Storage | S3-compatible store (for example SeaweedFS) or local disk. Not MinIO, because its community edition is archived |
| Graph and vectors | Cloud SQL for PostgreSQL + pgvector | PostgreSQL + pgvector |
| Job queue | Pub/Sub | NATS or Redis |
| Secrets | Secret Manager | HashiCorp Vault or Kubernetes secrets |
| Identity | Google IAM, IAP for the UI, Workload Identity | OIDC (Keycloak, Okta, AD FS) or LDAP |
| LLM judge | Gemini or Claude on Vertex AI, or any API that the user approves | Self-hosted open-weight model (vLLM), or an approved external API |
| Replay sandbox | Cloud Run jobs | Kubernetes pods with gVisor or Firecracker |
| Monitoring | Cloud Logging and Cloud Monitoring | Prometheus, Grafana, Loki |

**Portability rules**

- Each infrastructure service is behind an interface (object store, queue, secrets, identity, judge provider). The core never calls a cloud SDK directly.
- An air-gapped installation is an offline bundle of images and models. It makes no outbound calls and uses a self-hosted judge. Features that must have an external API are off, and the UI shows them as off.
- There is one installation for each organization. It evaluates many agents and projects, with access control for each project.
- You set redaction and retention for each project. The engine applies them at ingest, before it stores data. Redaction uses deterministic pseudonymization: a value always maps to the same token. Thus, the judge and the content match continue to operate on redacted data.

## Security and tenancy

The capture gateway is the component with the highest risk. It is in the path of the model traffic and tool traffic of an agent, and it holds provider keys. Thus, we make it secure before we release other parts.

**Threat model**

| Threat | Control |
| --- | --- |
| A person steals the provider API keys that the gateway holds | Keys are only in Secret Manager or Vault, and never in config or traces. The gateway gets them for each request through workload identity. Each key has the scope of one agent and project. We rotate the keys |
| An agent uses the gateway as a free proxy | Each agent gets its own credential (mTLS client certificate or signed token) for one project. Each credential has rate limits and spend limits |
| SSRF: an attacker sends the gateway to internal hosts | Egress allowlist for each project. By default, the gateway denies private IP ranges and cloud metadata endpoints. It does DNS-rebinding checks |
| Exposure of captured prompts and outputs | TLS for all connections. Encryption at rest (customer-managed keys on Google Cloud). Pseudonymization at ingest. Raw payloads must have a separate role, and the audit log records each access |
| Crafted spans from an external agent (payloads that are too large, prompt injection against the judge) | Schema validation, size limits and quotas for each agent. The judge gets span content as quoted data. The engine validates the judge output against a schema |
| Replay causes real side effects | Sandbox with no network, except for read-only tools on the allowlist. Tools with side effects are always stubs |
| Changes to evaluation results without permission | Append-only audit log of runs, verdicts and config changes. Suite results have a signature |

**Tenancy**

- There is one installation for each organization. A project is the unit of isolation.
- Each Postgres row has a project ID, and row-level security enforces it. Object storage uses one prefix for each project, with access policies that agree with it.
- Caches (judge results, embeddings) use the project as a key. Projects never share caches.
- The roles are viewer (graphs and scores), analyst (raw payloads) and admin (config, credentials, egress rules). Users sign in through Google IAM groups or OIDC.
- Regulated data can have a separate database schema, or a separate installation, for each project.

## Scale and cost

Replay is the largest part of the cost. Thus, it runs only on selected failures with a hard budget. The numbers below are targets for the plan. Measurements from the Phase 1 reference agent will replace them.

**Targets for the plan**

| Quantity | Target |
| --- | --- |
| Steps for each run | 50 typical, maximum 2,000 for a large swarm |
| Payload for each step | 8 KB median. 1 MB cap. The engine stores larger payloads one time by content hash |
| Runs for each suite | tasks × N, for example 200 tasks × 5 = 1,000 runs |
| Raw data for each suite | approximately 400 MB at the typical values above |
| Ingest | 1,000 runs each hour, continuously, on the smallest installation |
| Retention (default, you can configure it) | Raw payloads 30 days. Graphs, scores and verdicts 1 year |

**Cost of each suite run** = judge calls + embeddings + replay reruns (this includes the model cost of the agent during replay).

- **Judge:** The rule evaluators and reference evaluators run first and are free. The judge gives scores only to the causal path of failed runs and to a sample of passed runs. The engine caches the results by step hash and evaluator version.
- **Embeddings:** Only for steps that the ID match and the text-overlap match could not connect.
- **Replay:** For each selected failed run, replay examines the top 3 suspects. Each suspect gets one restoration replay from the cassette (no model cost). Then the placebo, corrected and resample arms run 8 reruns each. The maximum is 72 live reruns. An arm stops early when the result is clear, for example when the placebo passes in 3 of its first 4 reruns. Reference and ablation perturbations are optional. Without resample, the maximum is 48.
- **Budget:** Each suite run has a spend cap with a hard stop. The UI shows the cost of each component.

## Evaluation and scoring engine

The engine runs an agent against a suite of tasks and makes the two graphs for each run. It gives a score to each step and compares the results of different agent versions.

**Evaluator types**

| Type | Examples | Cost |
| --- | --- | --- |
| Rule | The tool call was successful, the JSON schema is valid, the handoff target is permitted, the step count is below the budget | Free |
| Reference | The final answer agrees with the expected answer, the tool args agree with the golden trajectory | Free |
| LLM judge | Faithfulness to inputs, obedience to instructions, quality of reasoning, blame | For each call |
| Counterfactual | Replay with a step changed. Does the output flip? | Some agent runs |

Evaluators are plugins with one interface. The input is a `Step` or `Run` with its causal context. The output is a `Score` with a value and a rationale. Judges can use any model. Thus, you can use a Claude, GPT or Gemini judge. If judges disagree, the engine reports it and does not hide it.

**Suite runs.** A suite is a list of tasks with optional expected outputs or golden trajectories. Each task runs N times (default 5), because agents are non-deterministic. Spectrum-based blame must have passed runs and failed runs of the same task.

**Regression view.** Two agent versions on the same suite give a diff. It shows the pass-rate change, new failed paths in the forward graph, and steps with lower scores.

**Validation of the engine.** No phase gate passes before we measure the outputs of the engine itself. In fault injection, we deliberately break one step in a known agent (an incorrect tool argument, a bad retrieval, an incorrect handoff, corrupted memory). Thus, we know the true cause.

| Benchmark or set | What it tests | Metric |
| --- | --- | --- |
| Fault injection on our reference agents | Each component: span-to-code match, data-flow edges, spectrum, replay | Precision and recall for each component. Blame top-3 step accuracy |
| [TraceElephant](https://arxiv.org/html/2604.22708) | Blame with full traces and environments that you can reproduce, with replay | Agent-level and step-level accuracy, top-3 step accuracy |
| [MP-Bench](https://arxiv.org/html/2603.25001v1) | Ranked blame when more than one cause is valid | nDCG |
| [Who&When](https://arxiv.org/pdf/2505.00212v3) | Judge-only blame on output-only logs | Agent-level and step-level accuracy, compared with published methods |
| Human-labelled sample, 50 runs for each reference agent | Calibration of the step scores and judge reliability | Correlation with human labels. Cohen's kappa between judges |

## Architecture decisions

| # | Decision | Alternatives that we examined | Why | Result |
| --- | --- | --- | --- | --- |
| ADR-1 | Ingest OTel GenAI and OpenInference, and normalize them to one internal schema | Custom SDK only; one schema only | Existing instrumentors already emit the two schemas. Most users do not change their agent code | We must follow two specs that change, and maintain a mapping layer |
| ADR-2 | Merge the static graph and the runtime graph | Runtime only; static only | Runtime alone cannot show untested paths or connect to code. Static alone cannot see dynamic tools or LLM routes | A static recognizer is necessary for each framework |
| ADR-3 | The reverse trace follows data-flow edges, and not the span tree | Span parent/child only | In swarms, causes go across branches (three agents later, an agent uses a tool result again) | The content match adds cost and some false links. Each edge has a confidence |
| ADR-4 | Blame gives a ranked set with evidence | One root cause | Failures frequently have more than one valid cause (MP-Bench) | The UI and the metrics must use top-k |
| ADR-5 | Python core, TypeScript adapters later | All TypeScript; Go | Most target frameworks are Python-first. Python has the best tools for static analysis and evals | TS agents get runtime capture from Phase 1 (OTLP, OpenInference JS) and static analysis in Phase 3 |
| ADR-6 | Postgres + pgvector for the graph at the start | Neo4j; Kùzu; Spanner Graph | One store that runs as Cloud SQL or as self-managed Postgres. Recursive CTEs can process paths of agent-run size | Examine this decision again if the reverse-trace query time becomes too long |
| ADR-7 | Data-flow edges and span-to-code links use explicit IDs first, then text overlap. Embeddings give only flagged low-confidence edges | Embedding similarity as the primary method | Boilerplate and paraphrase cause embeddings to connect steps that have no relation | We miss some real edges when agents paraphrase. Edge recall measures this |
| ADR-8 | The capture gateway is also the record/replay proxy | A separate replay service; framework-only replay | One component sees each call, for internal agents and external agents | The gateway is on the critical path. It must have the threat model and high availability |
| ADR-9 | The flip test compares each perturbation with a placebo replay at the same step, after an exact restoration check | Compare with an unchanged replay from the start; trust all replays that run | This isolates the effect of the perturbation from the effect of the replay mechanism. It also rejects runs that the harness cannot reproduce | A maximum of 72 live reruns for each failed run, and not 32 (48 without resample). A restoration failure prevents replay blame for that step |

## Risks and open questions

**Risks**

| Risk | Effect | Mitigation |
| --- | --- | --- |
| Changes to the spec: the OTel GenAI conventions have the status Development | New attribute names break ingest | Mapping layer with versions. Contract tests for each instrumentor version |
| The content match infers incorrect data-flow edges | Incorrect causal path, incorrect blame | Explicit IDs first. A confidence on each edge. Dashed lines for inferred edges |
| Bias and cost of the LLM judge | Scores that are not reliable or are expensive | Rule evaluators first. Judge ensembles on disputed steps. A cache for judge calls |
| Counterfactual replay has side effects (sent emails, writes) | Real damage during evaluation | Replay only in sandbox mode, with tool stubs from recorded outputs |
| Sensitive data in captured prompts and outputs | Privacy risk and compliance risk | Redaction hooks at ingest. Retention policy for each project |
| The static pass cannot see dynamic code (generated tools, `eval`) | Gaps in the forward graph | Runtime-only nodes fill the gaps. The UI flags them |

**Open questions**

- [ ] Which LangGraph agent is the Phase 1 reference target?
- [ ] What is the maximum budget for judge cost and replay cost in each suite run?
- [ ] Which external capture path is first: OTLP export or the capture gateway?
- [ ] Must private installations be fully air-gapped? This would prevent the use of all external judge APIs.
- [ ] Confirm the proposed numeric phase gates in the roadmap.
- [ ] Which open-source license will the engine use? What are the license terms of each benchmark dataset before use?

## Roadmap

Runtime traces are first, because they are useful for any agent without code analysis. The static merge follows after we prove blame.

> _Diagram: roadmap · 5 phases, 4 gates. Not exported; refer to the [source doc](https://claude.ai/artifact/XFr3xcXaL4S5EFb6TiigKC)._

Each gate must pass before the next phase starts. There are no dates until we answer the open questions. The gate thresholds are proposals that you must confirm.
