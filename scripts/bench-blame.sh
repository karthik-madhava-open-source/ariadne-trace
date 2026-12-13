#!/usr/bin/env bash
# Blame benchmarks: Who&When and TraceElephant.
#
#   scripts/bench-blame.sh fetch                 # download both datasets into .bench/data
#   scripts/bench-blame.sh run NAME DATASET ARGS  # one configuration -> .bench/results/NAME.json
#   scripts/bench-blame.sh table                 # markdown table of every result
#
# DATASET is ww-hc, ww-ag (Who&When Hand-Crafted / Algorithm-Generated) or te
# (TraceElephant). ARGS go to `ariadne-trace-blame bench`, for example
#   scripts/bench-blame.sh run sonnet-ww-hc ww-hc --judge anthropic --reference off --max-usd 3
# Judge replies are cached per configuration, so a rerun after a stop costs
# only the cases not yet answered. Run with `--judge count` first: it is free
# and prints the prompt size, from which the cost follows.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
BENCH="${ARIADNE_BENCH_DIR:-$ROOT/.bench}"
BIN="$ROOT/target/release/ariadne-trace-blame"
WW_REPO="https://github.com/mingyin1/Agents_Failure_Attribution"
TE_ZIP="https://huggingface.co/datasets/TraceElephant/TraceElephant/resolve/main/data.zip"

dataset_dir() {
  case "$1" in
    ww-hc) echo "$BENCH/data/who-when/Who&When/Hand-Crafted" ;;
    ww-ag) echo "$BENCH/data/who-when/Who&When/Algorithm-Generated" ;;
    te) echo "$BENCH/data/traceelephant/data" ;;
    *) echo "unknown dataset $1 (ww-hc, ww-ag or te)" >&2; exit 2 ;;
  esac
}

cmd="${1:-}"
shift || true
case "$cmd" in
  fetch)
    mkdir -p "$BENCH/data"
    if [ ! -d "$BENCH/data/who-when" ]; then
      git clone -q --depth 1 "$WW_REPO" "$BENCH/data/who-when"
    fi
    if [ ! -d "$BENCH/data/traceelephant/data" ]; then
      mkdir -p "$BENCH/data/traceelephant"
      curl -sSL -o "$BENCH/data/traceelephant/data.zip" "$TE_ZIP"
      (cd "$BENCH/data/traceelephant" && unzip -q data.zip && rm data.zip)
    fi
    echo "datasets in $BENCH/data"
    ;;
  run)
    name="$1"; data="$(dataset_dir "$2")"; shift 2
    cargo build -q --release -p ariadne-trace-blame --manifest-path "$ROOT/Cargo.toml"
    mkdir -p "$BENCH/results" "$BENCH/cache"
    "$BIN" bench --data "$data" --cache "$BENCH/cache/$name.jsonl" \
      --out "$BENCH/results/$name.predictions.jsonl" --max-calls "${ARIADNE_BENCH_MAX_CALLS:-2000}" "$@" \
      > "$BENCH/results/$name.json"
    echo "wrote $BENCH/results/$name.json"
    ;;
  table)
    args=()
    for f in "$BENCH"/results/*.json; do
      case "$f" in *.predictions.jsonl) continue ;; esac
      args+=(--result "$(basename "$f" .json)=$f")
    done
    cargo build -q --release -p ariadne-trace-blame --manifest-path "$ROOT/Cargo.toml"
    "$BIN" table "${args[@]}"
    ;;
  *)
    sed -n '2,14p' "$0"
    exit 2
    ;;
esac
