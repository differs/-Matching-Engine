#!/usr/bin/env bash
set -euo pipefail

OPS="${OPS:-300000}"
MIN_PRICE="${MIN_PRICE:-1}"
MAX_PRICE="${MAX_PRICE:-100000}"
QTY="${QTY:-1}"
BENCH_ONLY="${BENCH_ONLY:-replace_flow}"
OUT_DIR="${OUT_DIR:-target/profiles/replace_flow}"
PIN_FLAG="${PIN_FLAG:-}"

mkdir -p "$OUT_DIR"

if ! perf stat -e cycles true >/dev/null 2>&1; then
  cat >&2 <<'EOF'
perf is not available to the current user.
This host has kernel.perf_event_paranoid=3, which blocks CPU performance
counters for non-root users. Run the script on a machine with perf access,
or lower perf_event_paranoid / run as a privileged user.
EOF
  exit 1
fi

BENCH_ARGS=(
  --only "$BENCH_ONLY"
  --ops "$OPS"
  --min-price "$MIN_PRICE"
  --max-price "$MAX_PRICE"
  --qty "$QTY"
)

if [[ -n "$PIN_FLAG" ]]; then
  BENCH_ARGS+=("$PIN_FLAG")
fi

PERF_CMD=(cargo bench --bench engine_bench -- "${BENCH_ARGS[@]}")

echo "[profile] building benchmark binary" >&2
cargo bench --bench engine_bench --no-run >/dev/null

echo "[profile] perf stat: $BENCH_ONLY" >&2
perf stat -d -d -d -o "$OUT_DIR/perf.stat.txt" -- "${PERF_CMD[@]}" \
  > "$OUT_DIR/perf.run.log" 2>&1

echo "[profile] perf record: $BENCH_ONLY" >&2
perf record --call-graph dwarf -F 997 -o "$OUT_DIR/perf.data" -- "${PERF_CMD[@]}" \
  > "$OUT_DIR/perf.record.log" 2>&1

echo "[profile] perf report: $BENCH_ONLY" >&2
perf report --stdio -i "$OUT_DIR/perf.data" --sort symbol,dso,comm --percent-limit 2 \
  > "$OUT_DIR/perf.report.txt"

echo "[profile] flamegraph: $BENCH_ONLY" >&2
cargo flamegraph --bench engine_bench -o "$OUT_DIR/${BENCH_ONLY}.svg" -- \
  "${BENCH_ARGS[@]}"

cat <<EOF
Artifacts:
  $OUT_DIR/perf.stat.txt
  $OUT_DIR/perf.data
  $OUT_DIR/perf.report.txt
  $OUT_DIR/${BENCH_ONLY}.svg
EOF
