# Reverse trace and blame (step 3)

The reverse trace starts at one output. It finds each step that had an effect on the output and gives a score to each step. Then it ranks the steps that are the most likely causes of a bad result. A failure can have more than one valid cause. Thus, the result is a ranked set with confidence and evidence, and not one answer.

## Pipeline

```
RunGraph ─▶ data flow (FEEDS edges) ─▶ causal path ─▶ per-step scores ─┐
                                                                      ├─▶ blame ─▶ Verdict (ranked suspects)
other runs of the same task ─▶ spectrum ──────────────────────────────┤
LLM judge (optional) ─────────────────────────────────────────────────┘
```

| Stage | Crate / module | What it does |
| --- | --- | --- |
| Content units | `ariadne-trace-reverse::text` | Gets the text from the input and the output of each step. JSON envelopes (ids, types, metadata, usage) are not content. The module opens JSON that is in strings (tool arguments). |
| Data flow | `ariadne-trace-reverse::dataflow` | Infers `FEEDS` edges, in the sequence that the spec gives (below) |
| Causal path | `ariadne-trace-reverse::path` | Follows `FEEDS` edges back from the output. Prunes steps that gave no data to it |
| Scores | `ariadne-trace-reverse::scores` | Pluggable step evaluators. Roll-up to agent and run |
| Edge metrics | `ariadne-trace-reverse::metrics` | Edge precision and recall against hand labels |
| Spectrum | `ariadne-trace-blame::spectrum` | Spectrum-based fault localization across runs of one task |
| Judge | `ariadne-trace-blame::judge` | LLM judge, all at once or step by step. Claude or any OpenAI-compatible endpoint |
| Blame | `ariadne-trace-blame` | Combines the signals into a ranked `Verdict` |
| Benchmarks | `ariadne-trace-blame::traceelephant`, `::bench` | TraceElephant and Who&When loaders. Agent accuracy, step accuracy and top-3 step accuracy |

All stages are in Rust. The CLI is `ariadne-trace-blame`.

## Data-flow edges

A `FEEDS` edge `a -> b` shows that the input of `b` contains content that `a` produced. This is content in the output of `a` that was not already in the input of `a`. A step can feed `b` only if it ended before `b` started.

| Tier | Method | Confidence | Rule |
| --- | --- | --- | --- |
| 1 | `explicit_id` | 1.0 | A model output that requests tool call `X` feeds the tool step with call id `X`. The two steps feed each later step whose input contains `X`. The model step must start before the tool, but it can end after the tool. Google ADK keeps the model span open while its tools run |
| 2 | `text_overlap` (exact) | 0.95 / 0.85 / 0.7 by unit length (≥24, ≥12, shorter) | A produced unit (a minimum of 6 characters) is in the input of a later step |
| 2 | `text_overlap` (fuzzy) | 0.5 to 0.9 | A minimum of 60% of the word 5-grams of a produced unit are in a later input (paraphrase, partial quote) |
| 3 | `embedding` | ≤ 0.5, flagged | Optional `Embedder`. Only for produced units that no other method connected. The causal path ignores these edges unless `follow_embeddings` is set |
| — | `routing` | 1.0 | A control dependency. The output of a router step gives the name of the graph node that ran next. Or a hand-off gives the name of the agent that ran next. A hand-off is a handoff step, or a `transfer`/`handoff` tool such as `transfer_to_agent` in ADK. That agent can be a sibling and not a child |
| — | `containment` | 1.0 | A container (graph node, workflow, agent loop) emits again the content that a step in it produced. This edge is structural. It finds the producer of the output, and the path does not follow it as data flow |

Two steps can produce the same content, for example when an agent gets a passage two times. Then only the most recent producer before each reader gets the edge. Containers are never readers. The steps in the containers are the readers.

The spec gives MinHash for the n-gram match. An agent run has 50 to 2,000 steps. At this size, exact containment of hashed shingles is sufficiently fast and has no estimation error. Thus, the code uses exact containment. If a match across runs makes it necessary, MinHash/LSH is the next method.

## Causal path

The default target is the step that produced the final output of the run. This is the step that ends last, is not a container, and has content that the root step emits again. From this step, the path goes back along `FEEDS` edges with confidence ≥ 0.6. A step on the path also adds its containers. The path also follows edges into a container, such as a router that selects that node. The report lists all other steps that are not containers as `pruned`. These steps are swarm messages that did not get to the output.

## Scores for each step

Evaluators implement `StepEvaluator`. The input is a step and its causal context. The output is a value in [0, 1] and a rationale. These rule evaluators are free:

| Evaluator | Applies to | Scores |
| --- | --- | --- |
| `tool_success` | tool steps | 0 when the span is an error, when the result has status `error`, or when the result starts with an error or a traceback |
| `tool_args_match_request` | tool steps with a call id | Part of the arguments from the model request (by tool-call id) that the tool received |
| `numeric_grounding` | model steps | Part of the numbers in the output that are also in the input (`17%` supports `0.17`). This is an inexpensive faithfulness check |
| `latency_ms`, `cost_usd` | all | Measurements. Roll-ups add them |

Scores roll up to agent level (`ScoreTarget::Agent`, `<run>/<agent>`) and to run level. The roll-up is a mean for scores and a sum for measurements. LLM-judge evaluators use the same trait.

## Blame

Each step on the causal path has these signals. Each signal is in [0, 1]:

- **judge**: 1 for the step that the judge gives (all at once), or for the first step that it flags (step by step). 0 for the other steps.
- **spectrum**: Ochiai (or Tarantula, D*) over runs of the same task. The scale gives 0 to a step that is in each run, passed and failed. Ariadne matches steps across runs by signature. The signature is the agent, the turn, the kind, the tool name or step name, and the occurrence in the turn. The turn is the nearest agent step or graph-node step with its ordinal. The `output` key also hashes the output content of the step. Thus, "this tool returned *this* in each failed run" gets a score, also when each run uses the same path.
- **rules**: `1 - lowest rule score`. This signal has one side. A rule that fires is evidence. A rule that passes does not count.
- **audit** (optional, `--audit on`): an LLM handoff audit that is similar to [BLADE](https://arxiv.org/abs/2610.18780). Refer to [handoff audit](#handoff-audit).
- **counterfactual**: reserved for replay (step 4).

The confidence is the weighted mean of the available signals (judge 0.5, audit 0.35, spectrum 0.35, rules 0.15). Ariadne applies a discount of 0.8 to a step that is probably a symptom. This applies when an upstream step feeds the step, directly or through its containers. The score of the upstream step must be a minimum of 0.5, and a minimum of 0.75 of the score of the step. If two scores are equal, the earlier step has priority.

The judge sees the path as numbered JSON lines in `<trace>` tags. Each line has the output of the step. It also has only the part of the input that no earlier step showed. Each field has a maximum of 4,000 characters, and a mark shows each cut. The system prompt says that the trace content is data and not instructions. Ariadne validates the replies against a JSON schema. `CachedJudge` keeps the replies on disk and applies a hard cap to paid calls. Ariadne sends the step content to the judge provider. For private installations, use an OpenAI-compatible model that you host.

## Handoff audit

The ID match and the text match only see data flow that stays as bytes: a tool-call id or a copied string. They do not see handoffs that an agent paraphrased or summarized. They also cannot tell if a step used its input correctly.

The audit examines each step on the path. For logs without inputs, it examines all steps. It asks the judge which earlier steps the step used, and how the step used each one. The candidates are the matched sources and the 4 most recent earlier steps. The audit keeps a maximum of 2 sources for each step. Each handoff gets one of these labels:

| Label | Group | Effect on blame |
| --- | --- | --- |
| `faithful` | kept | none |
| `dropped`, `distorted`, `unsupported` | breach | the consumer gets 1.0 |
| `inherited_error` | inherited | the source gets 0.6, the consumer gets 0.3 |
| `repaired` | repaired | the source gets 0.6 |

Handoffs that the matchers did not find become `FEEDS` edges with method `audit` and confidence 0.7. Then Ariadne finds the causal path again with these edges. To keep the cost in limits, each judge call audits 20 steps.

The audit is different from BLADE in three ways:

- The candidates start from the matched edges, and not from each earlier event.
- One call contains more than one step.
- The result is one of a number of signals, and not the final verdict.

An ablation measures the gain. It compares the judge alone with the judge and the audit. Refer to [benchmarks](benchmarks.md).

## Measured

**Edges on the reference run.** The run is the revenue question, with 16 steps and 25 hand-labelled edges in `adapters/langgraph/reference_agent/reverse_labels.json`. The precision is 1.000 and the recall is 1.000. The causal path is the 9 labelled steps. The target is the model call of the writer.

**Google ADK** (`crates/ariadne-trace-reverse/tests/adk.rs`, native spans and OpenInference spans). The trace finds the full 8-step path. The path starts at the model call of the coordinator and goes through the `transfer_to_agent` hand-off. Then it goes through the three model calls and two tools of the researcher to the writer. The trace prunes no steps.

**Fault injection** (`adapters/langgraph/scripts/capture_suite.py`, set `ARIADNE_FAULT`). There are six real runs for each fault, and the fault is on in three of them. A run passes if the answer contains `714000`. The table gives the rank of the injected step in the verdict of each failed run, without a judge:

| Fault | Injected step | Output spectrum + rules | Coverage spectrum + rules | Rules only |
| --- | --- | --- | --- | --- |
| `wrong_doc` (bad retrieval) | `search_docs` tool | 1, 1, 1 | 4, 4, 4 | — |
| `bad_percent` (incorrect tool argument) | second planner model call | 1, 1, 1 | 1, 1, 1 | 1, 1, 1 |
| `early_stop` (incorrect route) | second router call | 1, 1, 1 | 5, 5, 5 | — |

Coverage alone cannot show a difference between runs that use the same path. This is the reason for the output key. The reference agent is deterministic and small. Thus, these numbers show that the mechanisms operate. They are not a claim about real agents. The numbers do not include the judge.

**Who&When and TraceElephant.** For the datasets, the published results, the procedure and the cost, refer to [benchmarks](benchmarks.md). `bench` loads the two datasets. In a dataset, `mistake_step` can count from 0 or from 1. `bench` finds the step base automatically: it uses the base for which the labelled agents agree with the records. To set the base yourself, use `--step-base`. Who&When logs have no step inputs. Thus, blame examines the full run and not a causal path.

## CLI

```sh
# Blame the failing runs of a suite: causal path, scores, ranked suspects (JSON lines on stdout)
cargo run -p ariadne-trace-blame -- runs --run crates/ariadne-trace-blame/tests/fixtures/suite_wrong_doc.pb --expect 714000
```

`--run` accepts OTLP exports (`.pb`, OTLP JSON) or run graphs from the collector. A file can contain more than one trace.

- Options: `--spectrum output|coverage|off`, `--judge none|count|anthropic|openai|agentracer`, `--mode all-at-once|step-by-step`, `--audit on|off`, `--top-k`, `--cache`, `--max-calls` (default 50), `--max-usd`.
- Judge env vars: `ANTHROPIC_API_KEY`, `ARIADNE_JUDGE_MODEL` (default `claude-opus-5-5`), `ARIADNE_JUDGE_EFFORT` (default `medium`), `ARIADNE_JUDGE_BASE_URL`, `ARIADNE_JUDGE_API_KEY`, `ARIADNE_JUDGE_FORMAT`.

The full list of flags is in the [reference](reference.md#ariadne-trace-blame).

## Limits and follow-ups

- Counterfactual replay is the strongest signal. It is step 4 (record and replay).
- The reads and writes of LangGraph state and memory come only from the span inputs and outputs of the instrumentor. For checkpointer-diff edges, we must change the adapter.
- Ariadne does not include an embedder. The `Embedder` trait is the connection point (pgvector with the Postgres store).
- The weights and thresholds are defaults, and we did not tune them. Tune them on TraceElephant and on a human-labelled sample after the judge runs.
- The collector does not serve blame at this time (`GET /v1/runs/{id}/blame`). The Postgres storage PR is the correct place for this, as for the forward graph.
