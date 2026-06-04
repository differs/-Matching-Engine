# Replace Flow High-Intensity Profile

Date: 2026-06-02

## Run Configuration

- Benchmark: `replace_flow`
- Ops: `300000`
- Price band: `1..100000`
- Qty: `1`
- Pinning: disabled (`--no-pin`)

Commands:

```bash
cargo bench --bench engine_bench -- --only replace_flow --ops 300000 --min-price 1 --max-price 100000 --qty 1 --no-pin
OPS=300000 MIN_PRICE=1 MAX_PRICE=100000 QTY=1 BENCH_ONLY=replace_flow OUT_DIR=target/profiles/replace_flow_high PIN_FLAG=--no-pin bash scripts/profile_replace_flow.sh
```

## Benchmark Results

### Plain Criterion Run

| Variant | Mean | Throughput |
| --- | ---: | ---: |
| `core/direct` | 6.3010 ms | 47.611 Melem/s |
| `adapter/mapped` | 4.7828 ms | 62.725 Melem/s |

### Profile-Captured Run

| Variant | Mean | Range | Throughput |
| --- | ---: | ---: | ---: |
| `core/direct` | 6.4736 ms | 6.3547..6.5433 ms | 46.342 Melem/s |
| `adapter/mapped` | 5.1475 ms | 5.0570..5.2590 ms | 58.281 Melem/s |

Notes:

- The `perf` run adds some overhead, so the profile-captured numbers are slightly slower than the plain Criterion run.
- `adapter/mapped` remains faster than `core/direct` in this scenario because the replace flow exercises a specific singleton path and the mapped wrapper overhead is not dominant.

## `perf stat`

- Task clock: 19.200 s
- Cycles: 70.694 B
- Instructions: 135.035 B
- IPC: 1.91
- Branch misses: 303.391 M
- L1d load misses: 190.663 M
- dTLB load misses: 1.939 M

Interpretation:

- IPC is moderate, so the run is not completely stalled on front-end issues.
- The replace path shows some memory translation pressure, especially in the TLB metrics.

## Hotspots

`perf report` shows two kinds of work:

1. Benchmark harness and analysis overhead from Criterion and Rayon.
2. The actual engine hot path inside `replace_limit`.

Main engine symbols:

- `matching_engine::engine::OrderBook::replace_singleton` at 13.90%
  - `matching_engine::engine::SideBook::replace_singleton_level`
  - `matching_engine::engine::LevelBitmap::move_singleton`
  - `matching_engine::engine::OrderBook::write_resting_node`
- `matching_engine::engine::OrderBook::replace_limit` at 11.93%
- `matching_engine::adapter::MappedOrderBook<Id>::replace_limit` appears in the mapped path at roughly 3.77% of samples in the call tree

Harness overhead visible in the same capture:

- `exp` in `libm.so.6` at 17.23%
- Several `criterion::...` and `rayon::...` frames around 12%

Conclusion:

- The core cost is in singleton replacement and bitmap/node updates, not in the adapter map lookup.
- The mapped wrapper is present, but it is not the dominant term in this scenario.
- The benchmark capture includes Criterion analysis frames, so for a cleaner engine-only profile, a dedicated non-Criterion driver would be the next step.

## Artifacts

- [`perf.stat.txt`](../target/profiles/replace_flow_high/perf.stat.txt)
- [`perf.report.txt`](../target/profiles/replace_flow_high/perf.report.txt)
- [`perf.data`](../target/profiles/replace_flow_high/perf.data)
- [`replace_flow.svg`](../target/profiles/replace_flow_high/replace_flow.svg)

