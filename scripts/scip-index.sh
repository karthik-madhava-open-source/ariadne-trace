#!/usr/bin/env bash
# Generate a SCIP index for a Python agent with scip-python (Pyright based), for
# the static pass: `ariadne-trace-static <root> --scip <out>` / `ariadne-trace-forward --scip <out>`.
#
#   scripts/scip-index.sh adapters/langgraph /tmp/reference_agent.scip
#
# Run inside the agent's environment (here via `uv run`) so scip-python can
# resolve installed packages. Needs Node.js for npx.
set -euo pipefail

SRC="$(cd "${1:?usage: scip-index.sh <python source root> [out.scip]}" && pwd)"
OUT="${2:-$SRC/index.scip}"
case "$OUT" in /*) ;; *) OUT="$PWD/$OUT" ;; esac
VERSION="${SCIP_PYTHON_VERSION:-0.6.8}"

cd "$SRC"
RUN=()
if [ -f pyproject.toml ] && command -v uv >/dev/null; then RUN=(uv run --quiet); fi
"${RUN[@]}" npx --yes "@sourcegraph/scip-python@${VERSION}" index . \
  --project-name "$(basename "$SRC")" --output "$OUT" >&2
echo "$OUT"
