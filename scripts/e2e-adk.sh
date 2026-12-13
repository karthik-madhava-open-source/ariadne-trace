#!/usr/bin/env bash
# End to end for Google ADK: start the Rust collector, run the ADK reference
# agent against it twice over OTLP/HTTP (OpenInference spans, then ADK's native
# GenAI spans), check both run graphs, then build the forward graph from them.
# Then the same for the ADK 2 workflow app (Workflow, MCP toolset, A2A agent).
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
PORT="${ARIADNE_E2E_PORT:-4398}"
BASE="http://127.0.0.1:${PORT}"
OUT="${TMPDIR:-/tmp}"

cargo build -q -p ariadne-trace-collector --manifest-path "$ROOT/Cargo.toml"
ARIADNE_COLLECTOR_ADDR="127.0.0.1:${PORT}" "$ROOT/target/debug/ariadne-trace-collector" &
COLLECTOR=$!
trap 'kill $COLLECTOR 2>/dev/null || true' EXIT

for _ in $(seq 1 50); do
  curl -sf "$BASE/healthz" >/dev/null && break
  sleep 0.1
done

cd "$ROOT/adapters/adk"
export ARIADNE_COLLECTOR_ENDPOINT="$BASE/v1/traces"
export ARIADNE_AGENT_VERSION="$(git -C "$ROOT" rev-parse --short HEAD 2>/dev/null || echo dev)"
uv run python -m reference_agent.agent "What is 17% of the 2025 revenue?"
uv run python -m reference_agent.agent --native "What is 17% of the 2025 revenue?"

RUNS=()
SEEN=()
rm -f "$OUT"/ariadne-e2e-adk-*.json "$OUT"/ariadne-e2e-adk2-*.json
for id in $(curl -sf "$BASE/v1/runs" | python3 -c 'import json,sys; print(" ".join(r["id"] for r in json.load(sys.stdin)))'); do
  curl -sf "$BASE/v1/runs/$id" > "$OUT/ariadne-e2e-adk-$id.json"
  SEEN+=("$id")
  RUNS+=(--run "$OUT/ariadne-e2e-adk-$id.json")
done

python3 - "$OUT"/ariadne-e2e-adk-*.json <<'PY'
import json, sys
graphs = [json.load(open(p)) for p in sys.argv[1:]]
assert len(graphs) == 2, len(graphs)
schemas = set()
for g in graphs:
    kinds = [s["kind"] for s in g["steps"]]
    assert kinds.count("workflow") == 1, kinds
    assert kinds.count("agent") == 4, kinds
    assert kinds.count("llm") == 5, kinds
    assert kinds.count("tool") == 3, kinds
    tools = [s for s in g["steps"] if s["kind"] == "tool"]
    assert [t["tool_call_id"] for t in tools] == ["call_transfer_to_agent_0", "call_search_docs_0", "call_calculator_1"], tools
    assert all(t.get("code", {}).get("file") == "reference_agent/agent.py" for t in tools[1:])
    assert g["run"]["input"] == "What is 17% of the 2025 revenue?", g["run"]["input"]
    assert g["run"]["final_output"].startswith("The answer is 714000.0 USD"), g["run"]["final_output"]
    assert {a["framework"] for a in g["agents"]} == {"google-adk"}
    parent_of = sum(1 for e in g["edges"] if e["kind"] == "PARENT_OF")
    assert parent_of == len(g["steps"]) - 1, parent_of
    schemas.add(next(s["schema"] for s in g["steps"] if s["kind"] == "agent"))
assert schemas == {"open_inference", "otel_gen_ai"}, schemas
print(f"e2e adk ok: {len(graphs)} runs (OpenInference and native ADK spans)")
PY

cd "$ROOT"
SCIP_ARGS=()
if command -v npx >/dev/null; then
  SCIP_ARGS=(--scip "$(scripts/scip-index.sh adapters/adk "$OUT/ariadne-e2e-adk.scip")")
fi
cargo run -q -p ariadne-trace-forward -- --src adapters/adk "${SCIP_ARGS[@]}" "${RUNS[@]}" \
  --labels adapters/adk/reference_agent/match_labels.json > "$OUT/ariadne-e2e-adk-forward.json"

python3 - "$OUT/ariadne-e2e-adk-forward.json" <<'PY'
import json, sys
d = json.load(open(sys.argv[1]))
m = d["metrics"]["all"]
assert m["labelled"] == 26 and m["precision"] == 1.0 and m["recall"] == 1.0, m
hit = {n["id"] for n in d["forward"]["nodes"] if n["coverage"] == "hit"}
assert {"graph:coordinator", "agent:research_pipeline", "tool:calculator", "tool:transfer_to_agent"} <= hit, hit
handoff = [e for e in d["forward"]["edges"] if e["kind"] == "MAY_HANDOFF_TO" and e["from"] == "agent:coordinator"]
assert handoff and handoff[0]["count"] == 2, handoff
assert not [n for n in d["forward"]["nodes"] if n["coverage"] == "runtime_only"]
assert not [e for e in d["forward"]["edges"] if e["coverage"] == "runtime_only"]
print(f"forward adk ok: precision {m['precision']}, recall {m['recall']}, scip={d['static']['scip']}")
PY

# ADK 2 workflow app: both span sources. The A2A fact checker's spans join the
# caller's trace, so each question is still one run.
cd "$ROOT/adapters/adk"
uv run python -m reference_agent.workflow_app "What is 17% of the 2025 revenue?"
uv run python -m reference_agent.workflow_app --native "What is 17% of the 2025 revenue?"

RUNS2=()
for id in $(curl -sf "$BASE/v1/runs" | python3 -c 'import json,sys; print(" ".join(r["id"] for r in json.load(sys.stdin)))'); do
  case " ${SEEN[*]} " in *" $id "*) continue ;; esac
  curl -sf "$BASE/v1/runs/$id" > "$OUT/ariadne-e2e-adk2-$id.json"
  RUNS2+=(--run "$OUT/ariadne-e2e-adk2-$id.json")
done

python3 - "$OUT"/ariadne-e2e-adk2-*.json <<'PY'
import json, sys
graphs = [json.load(open(p)) for p in sys.argv[1:]]
assert len(graphs) == 2, len(graphs)
for g in graphs:
    names = [s["name"] for s in g["steps"]]
    kinds = [s["kind"] for s in g["steps"]]
    # The app's workflow and the A2A checker's (OpenInference adds its
    # `invocation [app]` root around the first).
    assert kinds.count("workflow") in (2, 3), (kinds, names)
    assert any(n in ("invoke_workflow checker", "invocation [checker]") for n in names), names
    assert kinds.count("agent") == 4, (kinds, names)
    tools = [s for s in g["steps"] if s["kind"] == "tool"]
    assert [t["tool_name"] for t in tools] == ["find_passage", "arithmetic"], tools
    assert g["run"]["final_output"].startswith("The answer is 714000.0 USD"), g["run"]["final_output"]
print(f"e2e adk2 ok: {len(graphs)} runs")
PY

cd "$ROOT"
cargo run -q -p ariadne-trace-forward -- --src adapters/adk "${SCIP_ARGS[@]}" "${RUNS2[@]}" \
  --labels adapters/adk/reference_agent/workflow_match_labels.json > "$OUT/ariadne-e2e-adk2-forward.json"

python3 - "$OUT/ariadne-e2e-adk2-forward.json" <<'PY'
import json, sys
d = json.load(open(sys.argv[1]))
m = d["metrics"]["all"]
assert m["precision"] == 1.0 and m["recall"] == 1.0, m
hit = {n["id"] for n in d["forward"]["nodes"] if n["coverage"] == "hit"}
assert {"graph:research_workflow", "node:research_workflow/classify", "graph:checker", "tool:find_passage"} <= hit, hit
assert "node:research_workflow/decline" not in hit
a2a = [e for e in d["forward"]["edges"] if e["from"] == "agent:fact_checker" and e["to"] == "graph:checker"]
assert a2a and a2a[0]["count"] == 2, a2a
assert not [n for n in d["forward"]["nodes"] if n["coverage"] == "runtime_only"]
assert not [e for e in d["forward"]["edges"] if e["coverage"] == "runtime_only"]
print(f"forward adk2 ok: precision {m['precision']}, recall {m['recall']}")
PY
