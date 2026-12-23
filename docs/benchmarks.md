# Blame benchmarks

This document tells you how we measure the blame function of Ariadne (step 3, [reverse trace and blame](reverse-trace.md)). We use the two public failure-attribution benchmarks. The document also compares Ariadne with published methods.

## Contents

- [Datasets](#datasets)
- [Metrics and settings](#metrics-and-settings)
- [Published results for comparison](#published-results-for-comparison)
- [Ariadne results](#ariadne-results)
- [Run the benchmarks](#run-the-benchmarks)
- [Cost](#cost)
- [Self-hosted AgenTracer-style judge](#self-hosted-agentracer-style-judge)

## Datasets

| Dataset | Source | Cases | Contents of a trace |
| --- | --- | --- | --- |
| Who&When, Hand-Crafted | [GitHub](https://github.com/mingyin1/Agents_Failure_Attribution) (MIT) | 58 | Magentic-One chat logs: only the output of each step |
| Who&When, Algorithm-Generated | same | 126 | Teams that CaptainAgent made: only the output of each step |
| TraceElephant | [Hugging Face](https://huggingface.co/datasets/TraceElephant/TraceElephant) (CC BY 4.0) | 220 (218 labelled) | Full traces of Magentic-One, CaptainAgent and SWE-agent: inputs, outputs and tool logs |

Who&When logs have no step inputs. Thus, the data flow is not visible, and blame examines the full run. TraceElephant has inputs. Thus, blame follows the causal path.

## Metrics and settings

- **Agent accuracy**: The predicted agent is the same as the labelled agent. Uppercase and lowercase letters are equal.
- **Step accuracy**: The step with rank 1 is the same as the labelled decisive step. Ariadne also reports **top-3 step accuracy**. The published methods do not report this.
- **With / without reference**: This setting controls if the judge sees the correct answer (Who&When) or the test outcome (TraceElephant). The papers call this "w/ G" and "w/o G". The "without" setting is `bench --reference off`. It is more difficult and more realistic. Thus, it is the primary setting for Ariadne.

Each case gets a score. If the judge cannot answer a case, the case is a miss.

## Published results for comparison

The numbers are percentages, in the sequence agent / step. Each method uses a different backbone model. Be careful when you compare the numbers. Frequently, the backbone has as much effect as the method.

**Who&When**

| Method | Backbone | Reference | Hand-Crafted | Algorithm-Generated |
| --- | --- | --- | --- | --- |
| All-at-once (Who&When baseline, from the EMFA table) | GPT-4o | without | 48.3 / 5.2 | 59.5 / 15.9 |
| FAMAS ([arXiv 2509.13782](https://arxiv.org/abs/2509.13782), Table 2) | Qwen2.5-72B, 20 reruns for each task | with | 62.1 / 41.4 | 55.6 / 23.8 |
| AgenTracer-8B ([arXiv 2509.03312](https://arxiv.org/abs/2509.03312)) | fine-tuned Qwen3-8B | with | 69.1 / 20.7 | 69.6 / 42.9 |
| AgenTracer-8B | same | without | 63.8 / 20.7 | 63.7 / 37.3 |
| EMFA ([arXiv 2610.11600](https://arxiv.org/abs/2610.11600)) | GPT-4o | without | 74.1 / 32.8 | 66.7 / 50.0 |
| BLADE ([arXiv 2610.18780](https://arxiv.org/abs/2610.18780), Table 1) | refer to the paper | without | 58.6 / 31.0 | 66.7 / 54.0 |

FAMAS must have approximately 20 reruns of each task. The benchmark logs cannot supply these reruns. FAMAS is in the table only for reference.

**TraceElephant** ([arXiv 2604.22708](https://arxiv.org/abs/2604.22708), Table 2, average of the systems)

| Method | Reference | Agent | Step |
| --- | --- | --- | --- |
| All-at-once | with / without | 62.2 / 58.0 | 28.1 / 22.7 |
| Step-by-step | with / without | 60.9 / 54.0 | 16.7 / 12.5 |
| Static agentic | with / without | 65.9 / 59.1 | 30.3 / 26.1 |
| Dynamic agentic (re-runs the system) | with / without | 66.7 / 60.6 | 33.3 / 27.6 |

We did not find BLADE, EMFA or FAMAS results for TraceElephant.

## Ariadne results

We ran these benchmarks on 2026-12-13 with these settings:

- All-at-once judge, **without the reference answer**
- 4,000 characters for each field (1,500 for TraceElephant)
- Judge effort `medium`

The numbers are percentages, in the sequence agent / step / top-3 step. The total judge cost was approximately $6.20.

**Who&When**

| Run | Hand-Crafted (58) | Algorithm-Generated (126) | Cost |
| --- | --- | --- | --- |
| Rules only, no LLM (floor) | 6.9 / 1.7 / 10.3 | 49.2 / 15.9 / 50.0 | $0 |
| Ariadne + Claude Haiku 5.5 | 50.0 / 20.7 / 22.4 | 59.5 / 43.7 / 62.7 | $0.27 |
| Ariadne + Claude Haiku 5.5 + handoff audit | 56.9 / 29.3 / 37.9 | 60.3 / 43.7 / 69.8 | $1.06 |
| Ariadne + Claude Sonnet 5.5 | **62.1 / 32.8 / 32.8** | **63.5 / 46.0 / 60.3** | $4.56 |

**TraceElephant** (218 labelled cases)

| Run | Captain-Agent (85) | Magentic-One (89) | SWE-agent (44) | All | Cost |
| --- | --- | --- | --- | --- | --- |
| Rules only, no LLM (floor) | — | — | — | 33.9 / 7.3 / 15.1 | $0 |
| Ariadne + Claude Haiku 5.5 | 57.6 / 27.1 / 43.5 | 71.9 / 31.5 / 38.2 | 50.0 / 4.5 / 9.1 | 61.9 / 24.3 / 34.4 | $0.34 |

**How to read these numbers**

- **Comparison without the reference answer.** On Hand-Crafted, Ariadne with Sonnet 5.5 is better than BLADE (58.6 / 31.0). Its step accuracy is equal to EMFA (32.8), but EMFA finds the correct agent more frequently (74.1). On Algorithm-Generated, EMFA (66.7 / 50.0) and BLADE (66.7 / 54.0) are better than Ariadne. On TraceElephant, Ariadne with Haiku 5.5 is better than the all-at-once method of the paper (58.0 / 22.7). It is near the best method of the paper (60.6 / 27.6), which runs the system again.
- **Handoff audit gain** (Haiku 5.5, all other settings the same). On Hand-Crafted, the audit adds 6.9 agent points and 8.6 step points. These logs are longer, and agents paraphrase the hand-offs. On Algorithm-Generated, the top-1 step result does not change, but the top-3 result increases by 7.1 points.
- **Judge models are different between rows.** Sonnet 5.5 is newer than GPT-4o, which most papers used. Without the audit, the judge makes most of the verdict on these logs. The logs contain only outputs, and thus the spectrum and the rules have little data. Part of the gain is from the model and not from the method. Sonnet 5.5 with the audit is the correct direct comparison. On Hand-Crafted, it costs approximately $16.
- **SWE-agent step accuracy is low (4.5%).** The SWE-agent labels give the *tool* (`str_replace_editor`, `bash`) as the agent. The decisive steps are code edits, and only a test run shows that they are incorrect. Replay (step 4) is the signal for these faults.

## Run the benchmarks

```sh
scripts/bench-blame.sh fetch            # Who&When from GitHub, TraceElephant from Hugging Face (about 600 MB)

# Free dry run: prints the number of judge calls and the prompt size
scripts/bench-blame.sh run dry-ww-hc ww-hc --judge count --reference off

# Paid run with a hard spend cap (Claude judge; the model comes from ARIADNE_JUDGE_MODEL)
export ANTHROPIC_API_KEY=...
ARIADNE_JUDGE_MODEL=claude-sonnet-5-5 \
  scripts/bench-blame.sh run sonnet-ww-hc ww-hc --judge anthropic --reference off --max-usd 3

# Ablation: the same with the handoff audit
ARIADNE_JUDGE_MODEL=claude-haiku-5-5 \
  scripts/bench-blame.sh run haiku-audit-ww-hc ww-hc --judge anthropic --reference off --audit on --max-usd 1

scripts/bench-blame.sh table            # markdown table of every result in .bench/results
```

Each run keeps the judge replies in `.bench/cache/NAME.jsonl`. If the cap stops a run, run it again with a higher cap. You pay only for the cases that have no answer.

- `--every K` uses each K-th case. This gives a less expensive subset from all parts of the dataset.
- `--system NAME` uses only one TraceElephant system.

The tool also writes the predictions in the format of `evaluate.py` from TraceElephant.

## Cost

This table gives the prompt sizes from `--judge count` (all-at-once, 4,000 characters for each field):

| Dataset | Calls | Input tokens (audit off) | Calls / input tokens (audit on) |
| --- | --- | --- | --- |
| Who&When HC | 58 | approximately 0.87M | 232 / approximately 3.6M |
| Who&When AG | 126 | approximately 0.37M | 252 / approximately 0.76M |
| TraceElephant (1,500 characters for each field) | 218 | approximately 1.4M | not measured |

The output is approximately 1,000 to 3,000 tokens for each call. This includes the thinking of the model. With Claude prices, all-at-once on all of Who&When costs approximately:

- $0.40 with Haiku 5.5
- $5 to $7 with Sonnet 5.5
- $10 to $14 with Opus 5.5

`--max-usd` stops a run when the usage that the judge reports gets to the cap.

## Self-hosted AgenTracer-style judge

The AgenTracer-8B weights are not public. The authors say that they "currently have no plans to release the AgenTracer-8B model weights". Only the TracerTraj training data is available. Ariadne can run a model with the same type of training. For example, use a Qwen3-8B that you fine-tuned on TracerTraj, or your own copy of the weights. Serve the model with vLLM or SGLang and use the `agentracer` judge:

```sh
vllm serve ./my-agentracer-8b --served-model-name agentracer --port 8000
ARIADNE_JUDGE_BASE_URL=http://127.0.0.1:8000/v1 ARIADNE_JUDGE_MODEL=agentracer \
  scripts/bench-blame.sh run agentracer-ww-hc ww-hc --judge agentracer --reference off
```

The `agentracer` judge asks for the reply format of AgenTracer: the reasoning in `<think>` tags, then `<answer>agent | step</answer>`. It reads the last answer tag after the reasoning. It answers only all-at-once requests. Thus, you cannot use it with `--mode step-by-step` or `--audit on`.

For all other OpenAI-compatible models, use `--judge openai`. This judge asks for JSON that agrees with a schema. When you run a judge on your own hardware, the trace content stays in your organization.
