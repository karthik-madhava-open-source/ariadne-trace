# Blame benchmarks

How Ariadne's blame (step 3, [reverse trace and blame](reverse-trace.md)) is measured on the two public failure-attribution benchmarks, and how it compares with published methods.

## Contents

- [Datasets](#datasets)
- [Metrics and settings](#metrics-and-settings)
- [Published results to compare against](#published-results-to-compare-against)
- [Ariadne results](#ariadne-results)
- [Running the benchmarks](#running-the-benchmarks)
- [Cost](#cost)
- [Self-hosted AgenTracer-style judge](#self-hosted-agentracer-style-judge)

## Datasets

| Dataset | Source | Cases | What a trace holds |
| --- | --- | --- | --- |
| Who&When, Hand-Crafted | [GitHub](https://github.com/mingyin1/Agents_Failure_Attribution) (MIT) | 58 | Magentic-One chat logs: each step's output only |
| Who&When, Algorithm-Generated | same | 126 | CaptainAgent-generated teams: each step's output only |
| TraceElephant | [Hugging Face](https://huggingface.co/datasets/TraceElephant/TraceElephant) (CC BY 4.0) | 220 (218 labelled) | Full traces of Magentic-One, CaptainAgent and SWE-agent: inputs, outputs and tool logs |

Who&When logs have no step inputs, so data flow cannot be seen and blame covers the whole run. TraceElephant has inputs, so blame follows the causal path.

## Metrics and settings

- **Agent accuracy**: the predicted agent equals the labelled agent (case-insensitive).
- **Step accuracy**: the top-ranked step equals the labelled decisive step. Ariadne also reports **top-3 step accuracy**, which the published methods do not.
- **With / without reference**: whether the judge is told the correct answer (Who&When) or the test outcome (TraceElephant). The papers call this "w/ G" and "w/o G". `bench --reference off` is the "without" setting. Without the reference is the harder and more realistic setting, so it is Ariadne's headline.

Every case is scored, including those the judge could not answer, which count as misses.

## Published results to compare against

Percent, agent / step. Each method's own backbone model differs, so compare with care: the backbone often matters as much as the method.

**Who&When**

| Method | Backbone | Reference | Hand-Crafted | Algorithm-Generated |
| --- | --- | --- | --- | --- |
| All-at-once (Who&When baseline, from EMFA's table) | GPT-4o | without | 48.3 / 5.2 | 59.5 / 15.9 |
| FAMAS ([arXiv 2509.13782](https://arxiv.org/abs/2509.13782), Table 2) | Qwen2.5-72B, 20 reruns per task | with | 62.1 / 41.4 | 55.6 / 23.8 |
| AgenTracer-8B ([arXiv 2509.03312](https://arxiv.org/abs/2509.03312)) | fine-tuned Qwen3-8B | with | 69.1 / 20.7 | 69.6 / 42.9 |
| AgenTracer-8B | same | without | 63.8 / 20.7 | 63.7 / 37.3 |
| EMFA ([arXiv 2610.11600](https://arxiv.org/abs/2610.11600)) | GPT-4o | without | 74.1 / 32.8 | 66.7 / 50.0 |
| BLADE ([arXiv 2610.18780](https://arxiv.org/abs/2610.18780), Table 1) | see paper | without | 58.6 / 31.0 | 66.7 / 54.0 |

FAMAS needs about 20 reruns of each task, which the benchmark logs cannot provide. It is listed for reference only.

**TraceElephant** ([arXiv 2604.22708](https://arxiv.org/abs/2604.22708), Table 2, average over systems)

| Method | Reference | Agent | Step |
| --- | --- | --- | --- |
| All-at-once | with / without | 62.2 / 58.0 | 28.1 / 22.7 |
| Step-by-step | with / without | 60.9 / 54.0 | 16.7 / 12.5 |
| Static agentic | with / without | 65.9 / 59.1 | 30.3 / 26.1 |
| Dynamic agentic (re-runs the system) | with / without | 66.7 / 60.6 | 33.3 / 27.6 |

We have not found BLADE, EMFA or FAMAS results on TraceElephant.

## Ariadne results

Run on 2026-12-13, all-at-once judge, **without the reference answer**, 4,000 characters per field (1,500 for TraceElephant). Percent, agent / step / top-3 step. Judges ran at effort `medium`. Total judge cost: about $6.20.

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

**Reading these numbers**

- Against the published methods without the reference answer, Ariadne with Sonnet 5.5 beats BLADE (58.6 / 31.0) on Hand-Crafted and ties EMFA's step accuracy there (32.8), but EMFA names the right agent more often (74.1). On Algorithm-Generated, EMFA (66.7 / 50.0) and BLADE (66.7 / 54.0) lead. On TraceElephant, Ariadne with Haiku 5.5 is above the paper's all-at-once (58.0 / 22.7) and close to its best method (60.6 / 27.6), which re-runs the system.
- **Handoff audit gain** (Haiku 5.5, same settings otherwise): +6.9 agent and +8.6 step points on Hand-Crafted, the longer logs where hand-offs are paraphrased. On Algorithm-Generated, top-1 is unchanged, though top-3 rises by 7.1 points.
- Judge models differ between rows. Sonnet 5.5 is newer than the GPT-4o most papers used, and without the audit Ariadne's verdict on these logs is mostly the judge's, since output-only logs give the spectrum and the rules little to work with. Part of the gain is the model's, not the method's. Sonnet 5.5 with the audit is the fair head-to-head; on Hand-Crafted it costs about $16.
- SWE-agent step accuracy is low (4.5%). Its labels name the *tool* (`str_replace_editor`, `bash`) as the agent, and its decisive steps are code edits that only a test run reveals. Replay (step 4) is the signal for that.

## Running the benchmarks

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

Each run caches judge replies in `.bench/cache/NAME.jsonl`. A run stopped by its cap can be resumed by running it again with a higher cap, and only the unanswered cases are paid for. `--every K` takes every K-th case for a cheaper, spread-out subset, and `--system NAME` keeps one TraceElephant system. Predictions are also written in the format of TraceElephant's own `evaluate.py`.

## Cost

Prompt sizes from `--judge count` (all-at-once, 4,000 characters per field):

| Dataset | Calls | Input tokens (audit off) | Calls / input tokens (audit on) |
| --- | --- | --- | --- |
| Who&When HC | 58 | about 0.87M | 232 / about 3.6M |
| Who&When AG | 126 | about 0.37M | 252 / about 0.76M |
| TraceElephant (1,500 characters per field) | 218 | about 1.4M | not measured |

Output, including the model's thinking, is roughly 1,000 to 3,000 tokens per call. On Claude prices, all-at-once over all of Who&When comes to about $0.40 with Haiku 5.5, $5 to $7 with Sonnet 5.5, and $10 to $14 with Opus 5.5. `--max-usd` stops a run once the judge's reported usage reaches the cap.

## Self-hosted AgenTracer-style judge

The AgenTracer-8B weights are not public. Its authors say they "currently have no plans to release the AgenTracer-8B model weights", and only the TracerTraj training data is released. Ariadne can still run a model trained the same way, for example a Qwen3-8B fine-tuned on TracerTraj, or your own copy of the weights. Serve it with vLLM or SGLang and use the `agentracer` judge:

```sh
vllm serve ./my-agentracer-8b --served-model-name agentracer --port 8000
ARIADNE_JUDGE_BASE_URL=http://127.0.0.1:8000/v1 ARIADNE_JUDGE_MODEL=agentracer \
  scripts/bench-blame.sh run agentracer-ww-hc ww-hc --judge agentracer --reference off
```

The `agentracer` judge asks for AgenTracer's reply format: reasoning in `<think>` tags, then `<answer>agent | step</answer>`. It reads the last answer tag after the reasoning. It answers all-at-once requests only, so it cannot be used with `--mode step-by-step` or `--audit on`. Any other OpenAI-compatible model can use `--judge openai`, which asks for JSON constrained by a schema. Running a judge on your own hardware keeps trace content in-house.
