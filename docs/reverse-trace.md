# Reverse trace and blame (step 3)

Given one output, the reverse trace returns every step that influenced it, scores each step, and ranks the steps most likely to have caused a bad result. A failure can have more than one valid cause, so the result is a ranked set with confidence and evidence, not one answer.

## Pipeline

```
RunGraph ─▶ data flow (FEEDS edges) ─▶ causal path ─▶ per-step scores ─┐
                                                                      ├─▶ blame ─▶ Verdict (ranked suspects)
other runs of the same task ─▶ spectrum ──────────────────────────────┤
LLM judge (optional) ─────────────────────────────────────────────────┘
```

| Stage | Crate / module | What it does |
| --- | --- | --- |
| Content units | `ariadne-trace-reverse::text` | Pulls the text out of each step's input and output. JSON envelopes (ids, types, metadata, usage) are not content; JSON inside strings (tool arguments) is opened. |
| Data flow | `ariadne-trace-reverse::dataflow` | Infers `FEEDS` edges, in the spec's order (below) |
| Causal path | `ariadne-trace-reverse::path` | Walks `FEEDS` edges back from the output; prunes steps that fed nothing into it |
| Scores | `ariadne-trace-reverse::scores` | Pluggable step evaluators; roll-up to agent and run |
| Edge metrics | `ariadne-trace-reverse::metrics` | Edge precision and recall against hand labels |
| Spectrum | `ariadne-trace-blame::spectrum` | Spectrum-based fault localisation across runs of one task |
| Judge | `ariadne-trace-blame::judge` | LLM judge, all at once or step by step; Claude or any OpenAI-compatible endpoint |
| Blame | `ariadne-trace-blame` | Combines the signals into a ranked `Verdict` |
| Benchmarks | `ariadne-trace-blame::traceelephant`, `::bench` | TraceElephant and Who&When loaders; agent, step and top-3 step accuracy |

All of it is Rust. The CLI is `ariadne-trace-blame`.

## Data-flow edges

A `FEEDS` edge `a -> b` means `b`'s input contains content `a` produced: content in `a`'s output that was not already in `a`'s input. Only steps that finished before `b` started can feed it.

| Tier | Method | Confidence | Rule |
| --- | --- | --- | --- |
| 1 | `explicit_id` | 1.0 | A model output that requests tool call `X` feeds the tool step with call id `X`; both feed every later step whose input carries `X`. The requester only has to start before the tool, because Google ADK keeps the model's span open while its tools run |
| 2 | `text_overlap` (exact) | 0.95 / 0.85 / 0.7 by unit length (≥24, ≥12, shorter) | A produced unit (at least 6 characters) appears in a later step's input |
| 2 | `text_overlap` (fuzzy) | 0.5 to 0.9 | At least 60% of a produced unit's word 5-grams appear in a later input (paraphrase, partial quote) |
| 3 | `embedding` | ≤ 0.5, flagged | Optional `Embedder`; only for produced units nothing else linked. The causal path ignores these unless `follow_embeddings` is set |
| — | `routing` | 1.0 | A router step's output names the graph node that ran next, or a hand-off (a handoff step, or a `transfer`/`handoff` tool such as ADK's `transfer_to_agent`) names the agent that ran next, which may be a sibling rather than a child (control dependency) |
| — | `containment` | 1.0 | A container (graph node, workflow, agent loop) re-emits what a step inside it produced. Structural: used to find the output's producer, not followed as data flow |

When the same content was produced twice (a passage fetched twice), only the most recent producer before each reader gets the edge. Containers are never readers; the steps inside them are.

The spec names MinHash for n-gram matching. At agent-run size (50 to 2,000 steps) exact hashed-shingle containment is fast enough and has no estimation error, so that is what runs; MinHash/LSH is the path if cross-run matching needs it.

## Causal path

The default target is the step that produced the run's final output: the latest-ending non-container step whose content the root step re-emits. From there, `FEEDS` edges with confidence ≥ 0.6 are followed backwards. A step on the path pulls in its containers, and edges into a container (a router choosing that node) are followed too. Every non-container step not reached is listed as `pruned`: swarm chatter that never reached the output.

## Per-step scores

Evaluators implement `StepEvaluator` (a step plus its causal context in, a value in [0, 1] and a rationale out). The free rule evaluators:

| Evaluator | Applies to | Scores |
| --- | --- | --- |
| `tool_success` | tool steps | 0 when the span is an error, the result has status `error`, or the result starts with an error or traceback |
| `tool_args_match_request` | tool steps with a call id | Share of the arguments the model requested (by tool-call id) that reached the tool |
| `numeric_grounding` | model steps | Share of numbers in the output that appear in the input (`17%` supports `0.17`); a cheap faithfulness check |
| `latency_ms`, `cost_usd` | all | Measurements, summed in roll-ups |

Scores roll up to agent level (`ScoreTarget::Agent`, `<run>/<agent>`) and run level as means (sums for measurements). LLM-judge evaluators plug into the same trait.

## Blame

Signals per step on the causal path, each in [0, 1]:

- **judge**: 1 for the step the judge names (all at once) or the first step it flags (step by step), 0 for the rest.
- **spectrum**: Ochiai (or Tarantula, D*) over runs of the same task, rescaled so a step present in every run, passing and failing alike, scores 0. Steps are matched across runs by signature: agent, turn (nearest agent or graph-node step with its ordinal), kind, tool or step name, and occurrence within the turn. The `output` key also hashes the step's output content, so "this tool returned *this* in every failing run" scores even when every run takes the same path.
- **rules**: `1 - lowest rule score`. One-sided: a fired rule is evidence, a passed rule is not counted.
- **audit** (optional, `--audit on`): an LLM handoff audit in the style of [BLADE](https://arxiv.org/abs/2610.18780). See [handoff audit](#handoff-audit).
- **counterfactual**: reserved for replay (step 4).

Confidence is the weighted mean of the signals present (judge 0.5, audit 0.35, spectrum 0.35, rules 0.15). A step fed, directly or through its containers, by an upstream step scoring at least 0.5 and at least 0.75 of its own score is discounted by 0.8: it is more likely a symptom. Ties go to the earlier step.

Judges see the path as numbered JSON lines inside `<trace>` tags, each with the step's output and only the part of its input no earlier step showed, clipped to 4,000 characters per field with a marked cut. The system prompt says trace content is data, not instructions, and replies are validated against a JSON schema. `CachedJudge` caches replies on disk and enforces a hard cap on paid calls. Step content is sent to the judge provider; for private installs use an OpenAI-compatible self-hosted model.

## Handoff audit

ID and text matching only see data flow that survives as bytes: a tool-call id, a copied string. They miss paraphrased or summarised handoffs, and they cannot tell whether a step used its input well. The audit asks the judge, for each step on the path (every step, for logs without inputs), which earlier steps it relied on and how it used each one. The candidates are the matched sources plus the 4 most recent earlier steps, and at most 2 sources are kept per step. Each handoff gets one of these labels:

| Label | Group | Blame effect |
| --- | --- | --- |
| `faithful` | kept | none |
| `dropped`, `distorted`, `unsupported` | breach | consumer scores 1.0 |
| `inherited_error` | inherited | source scores 0.6, consumer 0.3 |
| `repaired` | repaired | source scores 0.6 |

Handoffs the matchers missed become `FEEDS` edges with method `audit` and confidence 0.7, and the causal path is walked again with them. Twenty steps are audited per judge call to bound cost. This differs from BLADE in three ways. Candidates start from the matched edges instead of every earlier event. Several steps share one call. And the result is one signal among several, not the final verdict. The gain is measured as an ablation, judge alone against judge plus audit, in [benchmarks](benchmarks.md).

## Measured

**Edges on the reference run** (revenue question, 16 steps, 25 hand-labelled edges in `adapters/langgraph/reference_agent/reverse_labels.json`): precision 1.000, recall 1.000; the causal path is the 9 labelled steps and the target is the writer's model call.

**Google ADK** (`crates/ariadne-trace-reverse/tests/adk.rs`, native and OpenInference spans): the full 8-step path from the coordinator's model call through the `transfer_to_agent` hand-off, the researcher's three model calls and two tools, to the writer, with nothing pruned.

**Fault injection** (`adapters/langgraph/scripts/capture_suite.py`, set `ARIADNE_FAULT`): six real runs per fault, faults on in three. Outcome set by whether the answer contains `714000`. Rank of the injected step in each failing run's verdict, no judge:

| Fault | Injected step | Output spectrum + rules | Coverage spectrum + rules | Rules only |
| --- | --- | --- | --- | --- |
| `wrong_doc` (bad retrieval) | `search_docs` tool | 1, 1, 1 | 4, 4, 4 | — |
| `bad_percent` (wrong tool argument) | second planner model call | 1, 1, 1 | 1, 1, 1 | 1, 1, 1 |
| `early_stop` (wrong route) | second router call | 1, 1, 1 | 5, 5, 5 | — |

Coverage alone cannot separate runs that take the same path, which is why the output key exists. The reference agent is deterministic and small, so these numbers show the mechanisms work; they are not a claim about real agents. The judge is not part of these numbers.

**Who&When and TraceElephant**: see [benchmarks](benchmarks.md) for the datasets, the published results to compare against, how to run them and what a run costs. Both load with `bench`. The step base (whether `mistake_step` counts from 0 or 1) is detected by checking which base makes the labelled agents match the records; override it with `--step-base`. Who&When logs have no step inputs, so blame covers the whole run instead of a causal path.

## CLI

```sh
# Blame the failing runs of a suite: causal path, scores, ranked suspects (JSON lines on stdout)
cargo run -p ariadne-trace-blame -- runs --run crates/ariadne-trace-blame/tests/fixtures/suite_wrong_doc.pb --expect 714000
```

`--run` takes OTLP exports (`.pb`, OTLP JSON; several traces per file are fine) or run graphs from the collector. Options: `--spectrum output|coverage|off`, `--judge none|count|anthropic|openai|agentracer`, `--mode all-at-once|step-by-step`, `--audit on|off`, `--top-k`, `--cache`, `--max-calls` (default 50), `--max-usd`. Judge env vars: `ANTHROPIC_API_KEY`, `ARIADNE_JUDGE_MODEL` (default `claude-opus-5-5`), `ARIADNE_JUDGE_EFFORT` (default `medium`), `ARIADNE_JUDGE_BASE_URL`, `ARIADNE_JUDGE_API_KEY`, `ARIADNE_JUDGE_FORMAT`. The full flag list is in the [reference](reference.md#ariadne-trace-blame).

## Limits and follow-ups

- Counterfactual replay, the strongest signal, is step 4 (record and replay).
- LangGraph state and memory reads and writes come only from what the instrumentor puts in span inputs and outputs; checkpointer-diff edges need adapter work.
- No embedder ships; the `Embedder` trait is the hook (pgvector with the Postgres store).
- Weights and thresholds are defaults, not tuned; tune them on TraceElephant and a human-labelled sample once the judge has been run.
- Not served from the collector yet (`GET /v1/runs/{id}/blame`); that fits the Postgres storage PR, as for the forward graph.
