# Ariadne Trace — design spec

Dec 11, 2026 · Karthik Madhava

> Exported from the [design spec doc](https://claude.ai/artifact/XFr3xcXaL4S5EFb6TiigKC) on 2026-12-11. The doc is the source of truth; re-export when it changes.

## Summary

Ariadne Trace (Ariadne for short) is an evaluation engine that turns any AI agent or agent swarm into two graphs: a forward flow graph of how code and control move, and a reverse trace graph that walks back from one output to every step that caused it. Each step on that reverse path is scored, and the step most likely to have caused a bad output is named.

**Problem.** Agent observability tools today show a timeline of spans. They do not tell you which agent, tool call or prompt is responsible for a wrong answer, and they do not connect runtime behaviour back to the source code that produced it.

**Goals**

- Build a forward graph for any agent, internal or external, by merging a static code map with runtime traces.
- Given any output, produce its causal path, a ranked root-cause verdict, and a score per step.
- Work with any framework through OpenTelemetry, with first-class adapters for LangGraph/LangChain, CrewAI, Microsoft Agent Framework (AutoGen's successor), AG2, Claude Agent SDK, OpenAI Agents SDK and Google ADK (Gemini).
- Run as an evaluation engine: batch runs against test suites, regression comparison between agent versions, self-hosted in the user's own Google Cloud project or a private non-cloud environment.

**Non-goals (v1)**

- Fixing the agent automatically.
- Replacing a general APM or log platform.
- Languages other than Python and TypeScript for static analysis.

## Landscape

The telemetry layer is largely solved and standardising; causal attribution and code linkage are not. That gap is where this engine sits.

| Area | State today | What we reuse or add |
| --- | --- | --- |
| [OTel GenAI agent spans](https://raw.githubusercontent.com/open-telemetry/semantic-conventions-genai/main/docs/gen-ai/gen-ai-agent-spans.md) | Status: Development. Defines create agent, invoke agent, invoke workflow, plan and execute tool spans | Primary ingest schema |
| [OpenInference](https://raw.githubusercontent.com/Arize-ai/openinference/main/README.md) | Auto-instrumentors for CrewAI, Google ADK, Google GenAI, Claude Agent SDK, OpenAI Agents SDK, AutoGen AgentChat, LangChain | Second ingest schema; adapters wrap these |
| Vendor tools (Datadog, Honeycomb, Arize, Logfire) | Ingest OTel GenAI or OpenInference traces; timeline views and span-level evals | We add: code linkage, causal graph, blame |
| [Who&When benchmark](https://arxiv.org/pdf/2505.00212v3) | 184 failure logs from 127 systems, 126 of them AG2-generated; agent outputs only, no inputs or runnable environments | Judge-only baseline; cannot test data-flow edges or replay |
| [MP-Bench](https://arxiv.org/html/2603.25001v1) | Argues a failure can have several valid root causes | Blame returns a ranked set, scored with ranking metrics (nDCG) |
| [TraceElephant](https://arxiv.org/html/2604.22708) | Full execution traces and reproducible environments; full traces improve attribution by up to 76.5% | Primary blame benchmark |

The OTel conventions are still in Development, so attribute names may change; the ingest layer normalises both schemas into one internal model.

## Prior art

Every technique Ariadne uses has a published precedent; what is new is putting them together on stock telemetry, linked to source code, and verified by intervention. The table names the closest work for each part and what Ariadne adds to it. Blame and replay are not built yet, so the "adds" column describes the design, not measured results.

| Work | What it does | What Ariadne adds |
| --- | --- | --- |
| [FAMAS](https://arxiv.org/html/2509.13782v1) (Sep 2025) | Spectrum-based blame: reruns a task k times and scores agent-action-state triples with a suspiciousness formula; 29.4% step accuracy on Who&When | Uses spectrum as one of three signals, not the verdict: it shortlists suspects that the judge cross-checks and replay confirms. Steps are matched across runs by a signature tied to the static node, so a suspicious step points to a file and line |
| [AgenTracer](https://arxiv.org/abs/2509.03312) (Sep 2025, ICLR 2026) | Builds failure labels with counterfactual replay and fault injection, then trains an 8B tracer that beats frontier judges by up to 18% | Runs counterfactual replay at evaluation time on the user's own agent, not only offline to make training labels, and on real tools through the per-tool side-effect policy. Judges are model-agnostic plugins, so a trained tracer such as AgenTracer's is a candidate judge rather than a competitor |
| [DoVer](https://arxiv.org/html/2512.06749v2) (Microsoft, Dec 2025) | Forms a failure hypothesis, edits an orchestrator message, replays 3 times and labels the hypothesis validated or refuted | Replaces the 2-of-3 rule with a statistical flip test (8 baseline and 8 perturbed reruns, Fisher's exact test, effect size and interval), perturbs any step type (tool, model, handoff, memory), and replays outside a benchmark through cassettes and the capture gateway |
| [Causal Agent Replay](https://arxiv.org/pdf/2606.08275) (Jun 2026) | Treats a run as a structural causal model: resamples step k, reruns K times, reports Wilson and bootstrap intervals and Shapley credit | Applies the same intervention idea to production agents: OTel and OpenInference ingest instead of a custom harness, a sandbox with per-tool side-effect policy, judge and spectrum signals to choose which steps to replay, and verdicts linked to code |
| [BLADE](https://arxiv.org/pdf/2610.18780) (Oct 2026) | Reconstructs dependencies backwards from the failure and has an LLM audit each handoff (misinterpretation, unverified adoption, propagation); 57.6% step accuracy across 1,228 runs | Builds the backward path from explicit IDs and text overlap recorded by adapters, so it works on stock telemetry, then confirms suspects by replay rather than by an LLM audit alone, and points each suspect at source code |
| [AgentFlow](https://arxiv.org/pdf/2607.01640) (Jul 2026) | Static Agent Dependency Graph for OpenAI Agents SDK, LangGraph, CrewAI, LlamaIndex and Semantic Kernel (143 constructs); no runtime traces | Overlays runtime spans on the static graph, so it shows hot paths, untested paths and runtime-only nodes, and uses the merged graph for blame. AgentFlow covers more frameworks today; Ariadne's recognisers cover LangGraph and Google ADK |

The benchmarks Ariadne reports on ([Who&When](https://arxiv.org/abs/2505.00212), [TraceElephant](https://arxiv.org/html/2604.22708), [MP-Bench](https://arxiv.org/html/2603.25001v1)) are listed under [Landscape](#landscape) and [Validating the engine itself](#evaluation-and-scoring-engine). [EMFA](https://arxiv.org/pdf/2610.11600) (backward information graph with LLM-annotated propagation, 50% step accuracy) and [ReplayRCA](https://arxiv.org/pdf/2610.41025) (placebo-controlled replay) are close relatives of BLADE and Causal Agent Replay respectively.

## Architecture

Two evidence streams, source code and runtime spans, feed one graph builder; every analysis reads the same graph store.

> _Diagram: engine architecture · 11 components. Not exported; see the [source doc](https://claude.ai/artifact/XFr3xcXaL4S5EFb6TiigKC)._

The suite runner drives the agent; the blame engine can rerun it with one step changed (dashed line) to test whether that step caused the output.

## Forward flow graph

The forward graph is the static code map with runtime traces laid over it: static analysis says what *can* happen, traces say what *did* happen, and the overlay shows both on one picture. The static half is close to [AgentFlow](https://arxiv.org/pdf/2607.01640)'s Agent Dependency Graph; the runtime overlay is what Ariadne adds.

**Static pass (no execution)**

1. Parse source with tree-sitter (Python, TypeScript) for fast, syntax-level detection of agent constructs.
2. Resolve the call graph with a type-aware indexer: scip-python (Pyright) for Python, scip-typescript (TypeScript compiler API) for TS. Calls it cannot resolve, such as dynamic dispatch, decorators and getattr, become low-confidence may-call edges.
3. Detect agent constructs with framework recognisers: LangGraph `StateGraph` nodes and edges, CrewAI `Agent`/`Task`/`Crew`, AutoGen agents and group chats, ADK `Agent` and sub-agents, `@tool` / `function_tool` decorators, system prompts and handoff targets.
4. Emit typed nodes (agent, tool, prompt, router, function) and edges (calls, hands off to, may route to), each tagged with file and line.

**Runtime pass (execution)**

1. Run the agent with OTel enabled, using the framework's adapter.
2. Collect spans: agent invocations, LLM calls, tool executions, handoffs, retrieval, memory reads and writes.
3. Record full inputs and outputs per span, plus the user's code location, injected by the adapter by wrapping each tool, agent and graph-node function, because stock instrumentors rarely emit it or point into framework code (`code.file.path`, `code.function`.name, `code.line.number`).

**Merge**

- Match each span to a static node by tool-call ID and registered name (agent, tool, graph node) first, then by adapter-injected code location, then by fuzzy signature match. Match precision and recall are reported for every reference agent.
- Static nodes never hit in any run are marked *dead or untested paths*.
- Spans with no static match (dynamic tools, generated code, remote agents) become *runtime-only* nodes.
- Edges carry counts and timings aggregated over many runs, so the graph shows hot paths and rare branches.

## Reverse trace

Given one output, the reverse trace returns the subgraph of every step that influenced it, ranks the steps most likely to have caused a bad result, and scores each step on the path.

**1. Causal path.** Start at the output node and walk backwards along *data-flow* edges, not just the span tree. A data-flow edge exists when a step's input contains content produced by an earlier step: a tool result quoted in a prompt, a message passed in a handoff, a memory read of an earlier write. Detection runs in a fixed order: explicit IDs (tool-call, message and handoff IDs); then exact or n-gram (MinHash) text overlap; embedding similarity last, only as a flagged low-confidence edge that blame ignores unless confirmed. Instrumentors do not emit LangGraph state or memory reads and writes, so adapters derive those edges from checkpointer diffs and callbacks. Edge precision is measured against hand-labelled runs. Steps that ran but fed nothing into the output are pruned, which removes swarm chatter that never reached the output. [BLADE](https://arxiv.org/pdf/2610.18780) and [EMFA](https://arxiv.org/pdf/2610.11600) also walk dependencies backwards from the failure.

**2. Blame / root cause.** Three signals combine into a ranked list of suspect steps:

- *Judge*: an LLM judge reads the causal path in order and names the first step where the trajectory went wrong (step-by-step and all-at-once modes, as in the Who&When baselines). [AgenTracer](https://arxiv.org/abs/2509.03312) shows that a small trained tracer can beat prompted frontier judges.
- *Spectrum*: across many runs of the same task, steps that appear more often in failing runs than passing runs score higher (spectrum-based fault localisation, as in [FAMAS](https://arxiv.org/html/2509.13782v1)). Steps are matched across runs by a canonical signature: agent, step kind, tool or static node, and occurrence index within the agent's turn.
- *Counterfactual replay*: for top suspects, replace the step's output with a corrected or alternative one, replay downstream, and test whether the final output flips (see Record and replay harness). This is the strongest evidence and the most expensive, so it runs only on the top 3. [DoVer](https://arxiv.org/html/2512.06749v2) and [Causal Agent Replay](https://arxiv.org/pdf/2606.08275) use the same intervention idea; see [Prior art](#prior-art).

The result is a ranked set with confidence, not a single verdict, because one failure can have several valid causes.

**3. Scores per step.** Every node on the causal path gets scores from pluggable evaluators: correctness of tool arguments, tool success, faithfulness of an LLM output to its inputs, instruction following, handoff appropriateness, cost and latency. Scores roll up to agent level and run level.

## Record and replay harness

Replay reruns an agent with one step's output changed, everything before that step held fixed, and decides statistically whether the final result changed.

**Recording.** Every run stores each model, tool, MCP and A2A request and response in a cassette in object storage, keyed by step signature and call order. Internal agents record through the adapter; external agents record through the capture gateway.

**Replay contract**

| Part of the run | What replay does |
| --- | --- |
| Before step k | Served from the cassette, so the prefix reproduces exactly |
| Step k | Its recorded output is replaced with the perturbation |
| After step k, model calls | Live |
| After step k, tool calls | Per-tool policy (below) |

Resume point: LangGraph resumes from its checkpoint at step k. The other frameworks re-execute from the start with every call before step k served from the cassette.

**Tool policy** (declared per tool in config)

- Read-only and deterministic: called live inside the sandbox.
- Side-effecting (email, payments, writes): never called. The recorded response is returned on an exact request match; otherwise a schema-valid simulated response is returned and flagged.
- Undeclared: treated as side-effecting.

**Perturbation source**, for each suspect step:

1. Corrected output: a judge model rewrites the step's output to remove the suspected error.
2. Reference output: taken from the suite's golden trajectory when one exists.
3. Ablation: the step's contribution is removed (for example an empty tool result) to test whether it was needed at all.
4. Resample: the step is re-drawn from the same model with its recorded input and sampling settings and a fresh seed, once per rerun, as in [Causal Agent Replay](https://arxiv.org/pdf/2606.08275). It asks whether *this particular* output caused the failure or any output the step could have produced would have. For tool steps, resample means a live call when the tool policy allows it; side-effecting tools have no resample arm.

**Restoration check.** Before any flip is trusted, each replay at step k is first run once with step k's *recorded* output injected and every later call served from the cassette, so no model spend. It must rebuild every recorded request exactly (canonical request hash, same call order) and end with the recorded final output. If it diverges, the harness, not the agent, changed the run: the first divergent call and a field diff are logged, the step is marked `not_restorable`, and blame for it falls back to judge and spectrum. A restoration failure is also a harness bug report, so the rate is tracked per framework adapter.

**Placebo arm.** The control for the flip test is a placebo replay: step k's recorded output is injected through the same resume and injection path as the perturbation, and everything after k runs live, M times. Comparing against the placebo, not against a replay from the start, cancels any effect of the replay mechanism itself (checkpoint resume, re-serialised state, a cold prompt cache), as in [ReplayRCA](https://arxiv.org/pdf/2610.41025). The placebo pass rate also tests whether the failure reproduces at all: the recorded run failed, so if the placebo passes in more than a set share of reruns (default 25%), the failure is flaky from step k on and the step is marked `not_reproducible` rather than credited or cleared.

**Flip test.** Each perturbation arm and the placebo arm run M times (default 8). A step is credited as a cause only when restoration passed, the failure reproduces under the placebo, and the perturbed pass rate exceeds the placebo pass rate significantly (one-sided Fisher's exact test, p < 0.05, Holm-corrected across the suspects and arms of one failed run). This is a stricter bar than [DoVer](https://arxiv.org/html/2512.06749v2)'s 2-of-3 replays and in line with [Causal Agent Replay](https://arxiv.org/pdf/2606.08275)'s repeated resampling. The effect is the pass-rate difference, perturbed minus placebo, reported with a Newcombe (Wilson-based) 95% interval. Each suite run has a replay cost cap.

Reading the corrected and resample arms together separates two kinds of fault:

| Corrected flips | Resample flips | Verdict | Meaning |
| --- | --- | --- | --- |
| Yes | No | `cause` | Systematic fault at step k: the prompt, tool, code or input leads the step to fail most times it runs |
| Yes | Yes | `cause_stochastic` | Unlucky draw: the step usually gets it right; retries, voting or a lower temperature would help |
| No | Yes | `cause_stochastic` | Same, and the judge's correction missed the real fault; the resample is the evidence |
| No | No | `not_cause` | Changing step k does not rescue the run |

Other verdicts: `not_restorable` (restoration failed), `not_reproducible` (placebo passes too often), and `inconclusive` (budget hit before M reruns per arm). Every verdict stores the arms' pass counts, the p-values and the restoration diff, so a reader can check the call.

**External agents.** A black-box agent cannot be paused mid-run. Replay works only if its calls go through the capture gateway and it can be restarted on the same task; the gateway then serves the cassette up to step k and injects the perturbation. Otherwise replay is off and blame uses judge and spectrum only.

**Known limits.** Hidden non-determinism (clock, randomness) and live external state; the restoration check catches the first before any live rerun, the placebo arm absorbs what is left. Cassette misses once a perturbed request differs are logged and lower that replay's confidence.

## Framework adapters

Every adapter does two jobs: a static recogniser that finds agent constructs in source, and a runtime hook that emits spans in our normalised schema. Where an OpenInference instrumentor exists, the runtime hook wraps it rather than re-implementing it.

| Framework | Runtime source | Static recogniser looks for | Swarm edges captured |
| --- | --- | --- | --- |
| Any (agnostic) | OTel GenAI or OpenInference spans over OTLP | Generic call graph only | `invoke_agent` parent/child |
| LangGraph / LangChain | OpenInference LangChain instrumentor + LangGraph callbacks | `StateGraph`, `add_node`, `add_edge`, conditional edges | Graph node transitions, state keys read and written |
| CrewAI | OpenInference CrewAI instrumentor | `Agent`, `Task`, `Crew`, `Flow`, process type | Task delegation, agent-to-agent |
| Microsoft Agent Framework / AutoGen 0.4 | Agent Framework's built-in OTel tracing; OpenInference AgentChat instrumentor for existing AutoGen agents | Agents, `GroupChat`, team classes, workflow executors and edges | Turn order, speaker selection |
| Claude Agent SDK | OpenInference Claude Agent SDK instrumentor + SDK hooks | `query()`, client sessions, tool and MCP server definitions, subagents | Subagent spawns, tool use |
| OpenAI Agents SDK | OpenInference OpenAI Agents instrumentor / trace processor | `Agent`, `handoffs`, `function_tool`, guardrails | Handoffs, guardrail trips |
| Google ADK (Gemini) | OpenInference Google ADK instrumentor; Google GenAI for raw Gemini calls | `Agent`, `sub_agents`, `SequentialAgent`/`ParallelAgent`/`LoopAgent`, tools | Sub-agent transfer, A2A calls |

AutoGen is in maintenance mode, with Microsoft Agent Framework 1.0 (April 2026) as its successor. AG2, the community fork, gets its own adapter in Phase 3. Remote agents (A2A, MCP servers, HTTP) are joined by propagating W3C trace context; when the remote side is not instrumented it appears as one opaque node with its inputs and outputs.

## Graph data model

One property graph holds static nodes, runtime steps and evaluation results, so the forward graph, reverse trace and scores are all queries over the same data.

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
- Runtime: `PARENT_OF` (span tree), `FOLLOWS` (time order), `FEEDS` (data flow, with match method and confidence), `INSTANCE_OF` (step to static node)

**Storage.** Raw spans land in an OTLP collector and are kept as Parquet in object storage (Google Cloud Storage, or an S3-compatible store in private environments). The graph lives in a graph-capable store; recommended start is Postgres with recursive CTEs (Cloud SQL on Google Cloud, self-managed Postgres in private environments), moving to a dedicated graph database only if reverse-trace queries get slow. Embeddings for content matching use pgvector in the same Postgres.

## Deployment environments

The engine is one portable core that runs entirely inside the user's boundary: their own Google Cloud project or a private non-cloud environment. Agent data, prompts and traces stay inside that boundary, and there is no vendor-hosted control plane. The one exception is an external judge API: the user approves it per project, and step content sent for judging then leaves the boundary.

> _Diagram: deployment boundary · internal and external agents. Not exported; see the [source doc](https://claude.ai/artifact/XFr3xcXaL4S5EFb6TiigKC)._

An internal agent reports through its adapter; an external agent either exports spans or routes its calls through the capture gateway, which forwards them to the real model and tool hosts.

**Internal and external agents**

|  | Internal agent | External agent |
| --- | --- | --- |
| Definition | Source code available to the engine | Third-party or remote; no source access |
| Static pass | Full | Skipped |
| Runtime capture | Framework adapter, in process | OTLP export if the agent emits it, otherwise the capture gateway |
| Forward graph | Static and runtime merged | Runtime only; agents, tools and handoffs inferred from traffic |
| Blame | Judge, spectrum, replay | Judge and spectrum; replay only if the agent can be re-run with recorded tool outputs |
| Verdict points to | File, line, step, agent | Step and agent |

**Capturing an external agent** (best first)

1. **OTLP export.** The agent or its vendor sends OTel GenAI or OpenInference spans to the engine's collector, authenticated with mTLS or a token.
2. **Capture gateway.** The agent's model, tool, MCP and A2A calls are routed through the engine's proxy, which records each request and response as a step. For HTTP model and tool calls the only agent-side change is a base URL. It cannot see MCP servers over stdio, local tools (code execution, file system) or hard-coded endpoints, and it handles streaming (SSE) responses explicitly. It doubles as the record/replay proxy.
3. **Input and output only.** Only task inputs and final outputs are seen. The engine scores outputs and compares runs, but cannot build an internal graph.

**Hosting modes**

| Component | Google Cloud (user's project) | Private, non-cloud |
| --- | --- | --- |
| Packaging | Terraform module + container images | Helm chart for Kubernetes; Docker Compose for one host |
| Compute | Cloud Run; GKE for large swarms | Kubernetes or VMs |
| Span collector | OpenTelemetry Collector on Cloud Run | OpenTelemetry Collector |
| Object storage | Cloud Storage | S3-compatible store (for example SeaweedFS) or local disk; not MinIO, whose community edition is archived |
| Graph and vectors | Cloud SQL for PostgreSQL + pgvector | PostgreSQL + pgvector |
| Job queue | Pub/Sub | NATS or Redis |
| Secrets | Secret Manager | HashiCorp Vault or Kubernetes secrets |
| Identity | Google IAM, IAP for the UI, Workload Identity | OIDC (Keycloak, Okta, AD FS) or LDAP |
| LLM judge | Gemini or Claude on Vertex AI, or any API the user approves | Self-hosted open-weight model (vLLM), or an approved external API |
| Replay sandbox | Cloud Run jobs | Kubernetes pods with gVisor or Firecracker |
| Monitoring | Cloud Logging and Cloud Monitoring | Prometheus, Grafana, Loki |

**Portability rules**

- Every infrastructure service sits behind an interface (object store, queue, secrets, identity, judge provider); the core never calls a cloud SDK directly.
- Air-gapped installs ship as an offline bundle of images and models, make no outbound calls, and use a self-hosted judge. Features that need an external API are switched off and shown as off.
- One install per organisation; it evaluates many agents and projects, with access control per project.
- Redaction and retention are set per project and applied at ingest, before anything is stored. Redaction uses deterministic pseudonymisation (a value always maps to the same token), so the judge and content matching still work on redacted data.

## Security and tenancy

The capture gateway is the highest-risk component: it sits in the path of an agent's model and tool traffic and holds provider keys, so it is locked down before anything else ships.

**Threat model**

| Threat | Control |
| --- | --- |
| Theft of provider API keys held by the gateway | Keys live only in Secret Manager or Vault, never in config or traces; fetched per request through workload identity; scoped per agent and project; rotated |
| An agent uses the gateway as a free proxy | Each agent gets its own credential (mTLS client certificate or signed token) bound to one project; rate and spend limits per credential |
| SSRF: the gateway is steered to internal hosts | Egress allowlist per project; private IP ranges and cloud metadata endpoints denied by default; DNS-rebinding checks |
| Exposure of captured prompts and outputs | TLS everywhere; encryption at rest (customer-managed keys on Google Cloud); pseudonymisation at ingest; raw payloads need a separate role, and every access is audit-logged |
| Crafted spans from an external agent (oversized payloads, prompt injection aimed at the judge) | Schema validation, size limits and quotas per agent; span content passed to judges as quoted data; judge output validated against a schema |
| Replay triggers real side effects | Sandbox with no network except allowlisted read-only tools; side-effecting tools always stubbed |
| Tampering with evaluation results | Append-only audit log of runs, verdicts and config changes; suite results signed |

**Tenancy**

- One install per organisation; a project is the unit of isolation.
- Every Postgres row carries a project ID enforced by row-level security; object storage uses one prefix per project with matching access policies.
- Caches (judge results, embeddings) are keyed by project and never shared across projects.
- Roles: viewer (graphs and scores), analyst (raw payloads), admin (config, credentials, egress rules). Sign-in through Google IAM groups or OIDC.
- Regulated data can get a separate database schema, or a separate install, per project.

## Scale and cost

Replay dominates cost, so it runs only on selected failures under a hard budget. The figures below are planning targets, to be replaced by measurements from the Phase 1 reference agent.

**Planning targets**

| Quantity | Target |
| --- | --- |
| Steps per run | 50 typical, up to 2,000 for a large swarm |
| Payload per step | 8 KB median; 1 MB cap, larger payloads stored once by content hash |
| Runs per suite | tasks × N, e.g. 200 tasks × 5 = 1,000 runs |
| Raw data per suite | about 400 MB at the typical values above |
| Ingest | 1,000 runs per hour sustained on the smallest install |
| Retention (default, configurable) | Raw payloads 30 days; graphs, scores and verdicts 1 year |

**Cost per suite run** = judge calls + embeddings + replay reruns (the agent's own model spend during replay counts here).

- **Judge:** rule and reference evaluators run first and are free. The judge scores only the causal path of failed runs plus a sample of passing runs. Results are cached by step hash and evaluator version.
- **Embeddings:** only for steps that ID and text-overlap matching could not link.
- **Replay:** per failed run selected, for each of the top 3 suspects: one restoration replay served from the cassette (no model spend), then placebo, corrected and resample arms of 8 reruns each = 72 live reruns at most. An arm stops early once the result is settled, for example when the placebo passes in 3 of its first 4 reruns. Reference and ablation perturbations are opt-in; turning off resample brings the cap to 48.
- **Budget:** each suite run has a spend cap with a hard stop, and the UI shows spend by component.

## Evaluation and scoring engine

The engine runs an agent against a suite of tasks, builds both graphs for every run, scores every step, and compares results between agent versions.

**Evaluator types**

| Type | Examples | Cost |
| --- | --- | --- |
| Rule | Tool call succeeded, JSON schema valid, handoff target allowed, step count under budget | Free |
| Reference | Final answer matches expected, tool args match golden trajectory | Free |
| LLM judge | Faithfulness to inputs, instruction following, reasoning quality, blame | Per call |
| Counterfactual | Replay with a step changed; does the output flip | Several agent runs |

Evaluators are plugins with one interface: take a `Step` or `Run` plus its causal context, return a `Score` with value and rationale. Judges are model-agnostic, so a Claude, GPT or Gemini judge can be swapped in, and judge disagreement is reported rather than hidden.

**Suite runs.** A suite is a list of tasks with optional expected outputs or golden trajectories. Each task runs N times (default 5) because agents are non-deterministic; spectrum-based blame needs both passing and failing runs of the same task.

**Regression view.** Two agent versions on the same suite produce a diff: pass-rate change, new failing paths in the forward graph, and steps whose scores dropped.

**Validating the engine itself.** No phase gate passes until the engine's own outputs are measured. Fault injection means deliberately breaking one step in a known agent (a wrong tool argument, a bad retrieval, a wrong handoff, corrupted memory), so the true cause is known.

| Benchmark or set | What it tests | Metric |
| --- | --- | --- |
| Fault injection on our reference agents | Every component: span-to-code match, data-flow edges, spectrum, replay | Precision and recall per component; blame top-3 step accuracy |
| [TraceElephant](https://arxiv.org/html/2604.22708) | Blame with full traces and reproducible environments, including replay | Agent- and step-level accuracy, top-3 step accuracy |
| [MP-Bench](https://arxiv.org/html/2603.25001v1) | Ranked blame where several causes are valid | nDCG |
| [Who&When](https://arxiv.org/pdf/2505.00212v3) | Judge-only blame on output-only logs | Agent- and step-level accuracy, compared with published methods |
| Human-labelled sample, 50 runs per reference agent | Per-step score calibration and judge reliability | Correlation with human labels; Cohen's kappa between judges |

## Architecture decisions

| # | Decision | Alternatives considered | Why | Consequence |
| --- | --- | --- | --- | --- |
| ADR-1 | Ingest OTel GenAI and OpenInference, normalise to one internal schema | Custom SDK only; one schema only | Both are already emitted by existing instrumentors; zero agent code changes for most users | Must track two evolving specs; a mapping layer to maintain |
| ADR-2 | Merge static + runtime graphs | Runtime only; static only | Runtime alone cannot show untested paths or link to code; static alone cannot see dynamic tools or LLM routing | Static recognisers needed per framework |
| ADR-3 | Reverse trace follows data-flow edges, not the span tree | Span parent/child only | In swarms, causality crosses branches (a tool result reused three agents later) | Content matching adds cost and some false links; each edge carries a confidence |
| ADR-4 | Blame returns a ranked set with evidence | Single root cause | Failures often have more than one valid cause (MP-Bench) | UI and metrics must handle top-k |
| ADR-5 | Python core, TypeScript adapters later | All TypeScript; Go | Most target frameworks are Python-first; best tooling for static analysis and evals | TS agents get runtime capture from Phase 1 (OTLP, OpenInference JS) and static analysis in Phase 3 |
| ADR-6 | Postgres + pgvector for the graph at start | Neo4j; Kùzu; Spanner Graph | One store that runs as Cloud SQL or self-managed Postgres; recursive CTEs handle paths of agent-run size | Revisit if reverse-trace query time grows too large |
| ADR-7 | Data-flow edges and span-to-code links use explicit IDs first, then text overlap; embeddings only as flagged low-confidence edges | Embedding similarity as the primary method | Boilerplate and paraphrase make embeddings link unrelated steps | Some real edges are missed when agents paraphrase; tracked as edge recall |
| ADR-8 | The capture gateway doubles as the record/replay proxy | A separate replay service; framework-only replay | One component sees every call, for internal and external agents alike | The gateway is on the critical path; needs the threat model and high availability |
| ADR-9 | The flip test compares each perturbation to a placebo replay at the same step, after an exact restoration check | Compare to an unchanged replay from the start; trust any replay that runs | Separates the effect of the perturbation from the effect of the replay mechanism, and rejects runs the harness cannot reproduce | Up to 72 live reruns per failed run instead of 32 (48 without resample); a restoration failure blocks replay blame for that step |

## Risks and open questions

**Risks**

| Risk | Impact | Mitigation |
| --- | --- | --- |
| Spec churn: OTel GenAI conventions are in Development | Attribute renames break ingest | Versioned mapping layer; contract tests per instrumentor version |
| Data-flow edges inferred wrongly by content matching | Wrong causal path, wrong blame | Prefer explicit IDs; confidence on every edge; show inferred edges dashed |
| LLM-judge bias and cost | Unreliable or expensive scores | Rule evaluators first; judge ensembles on disputed steps; cache judge calls |
| Counterfactual replay has side effects (emails sent, writes made) | Real-world damage during evaluation | Replay only in sandbox mode with tools stubbed from recorded outputs |
| Sensitive data in captured prompts and outputs | Privacy and compliance exposure | Redaction hooks at ingest; per-project retention policy |
| Dynamic code (generated tools, `eval`) invisible to static pass | Gaps in forward graph | Runtime-only nodes fill gaps; flagged in UI |

**Open questions**

- [ ] Which LangGraph agent is the Phase 1 reference target?
- [ ] Budget ceiling per suite run for judge and replay spend?
- [ ] Which external capture path matters first: OTLP export or the capture gateway?
- [ ] Must private installs run fully air-gapped, ruling out any external judge API?
- [ ] Confirm the proposed numeric phase gates in the roadmap.
- [ ] Open-source licence for the engine, and licence terms of each benchmark dataset before use.

## Roadmap

Runtime tracing ships first because it gives value on any agent with no code analysis; static merge follows once blame is proven.

> _Diagram: roadmap · 5 phases, 4 gates. Not exported; see the [source doc](https://claude.ai/artifact/XFr3xcXaL4S5EFb6TiigKC)._

Each gate must pass before the next phase starts; no dates are set until the open questions are answered. Gate thresholds are proposals to confirm.
