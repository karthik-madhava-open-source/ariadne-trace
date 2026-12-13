#!/usr/bin/env bash
# End to end: start the Rust collector, run the LangGraph reference agent
# against it over OTLP/HTTP, and check the run graph the collector returns.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
PORT="${AE_E2E_PORT:-4399}"
BASE="http://127.0.0.1:${PORT}"

cargo build -q -p ae-collector --manifest-path "$ROOT/Cargo.toml"
AE_COLLECTOR_ADDR="127.0.0.1:${PORT}" "$ROOT/target/debug/ae-collector" &
COLLECTOR=$!
trap 'kill $COLLECTOR 2>/dev/null || true' EXIT

for _ in $(seq 1 50); do
  curl -sf "$BASE/healthz" >/dev/null && break
  sleep 0.1
done

cd "$ROOT/adapters/langgraph"
AE_COLLECTOR_ENDPOINT="$BASE/v1/traces" AE_AGENT_VERSION="$(git -C "$ROOT" rev-parse --short HEAD 2>/dev/null || echo dev)" \
  uv run python -m reference_agent.agent "What is 17% of the 2025 revenue?"

RUN_ID="$(curl -sf "$BASE/v1/runs" | python3 -c 'import json,sys; print(json.load(sys.stdin)[0]["id"])')"
curl -sf "$BASE/v1/runs/$RUN_ID" > "${TMPDIR:-/tmp}/ae-e2e-run.json"

python3 - "${TMPDIR:-/tmp}/ae-e2e-run.json" <<'PY'
import json, sys
g = json.load(open(sys.argv[1]))
kinds = [s["kind"] for s in g["steps"]]
assert kinds.count("workflow") == 1, kinds
assert kinds.count("node") == 6, kinds
assert kinds.count("llm") == 4, kinds
assert kinds.count("tool") == 2, kinds
tools = [s for s in g["steps"] if s["kind"] == "tool"]
assert [t["tool_call_id"] for t in tools] == ["call_search_docs_0", "call_calculator_1"], tools
assert all(t.get("code", {}).get("file") == "reference_agent/agent.py" for t in tools)
assert "714000" in g["run"]["final_output"]
parent_of = sum(1 for e in g["edges"] if e["kind"] == "PARENT_OF")
assert parent_of == len(g["steps"]) - 1, parent_of
print(f"e2e ok: run {g['run']['id']}, {len(g['steps'])} steps, {len(g['edges'])} edges")
PY
