# Matching Engine

Core-only Rust limit-order matching engine designed for fixed tick ranges and high-throughput local benchmarking.

## Design

- Single-threaded matching core
- Fixed price ladder per side
- FIFO queues per price level
- Preallocated order pool with opaque handles for cancel/modify
- No network, storage, or persistence layer

## Run

```bash
cargo test
cargo run --release --bin tps -- --scenario single --orders 5000000
cargo run --release --bin tps -- --scenario single --orders 5000000 --warmup-orders 1000000
cargo run --release --bin tps -- --scenario single --orders 5000000 --warmup-orders 1000000 --settle-ms 250
cargo bench --bench engine_bench -- --ops 50000 --min-price 1 --max-price 100000 --qty 1
```

## Benchmark modes

- `single`: one deep price level, aggressive taker flow
- `ladder`: spread-walking flow across multiple levels
- `mixed`: randomized flow with both resting and aggressive orders
- Criterion bench groups:
  - `match_hot`: aggressive matching path
  - `partial_fill`: repeated partial fills against a large resting order
  - `cancel_storm`: mass cancel path after seeding resting orders
  - `replace_flow`: in-place amend flow that preserves the logical order identity
  - `replace_flip`: alternating side change flow that isolates no-fill detach/attach overhead

Benchmark CLI flags:

- `--ops`: number of benchmark iterations per scenario
- `--min-price` / `--max-price`: integer tick price band for the book
- `--qty`: order quantity used across scenarios
- `--only`: run a single Criterion group, one of `all`, `match_hot`, `partial_fill`, `cancel_storm`, `replace_flow`, `replace_flip`
- `--no-pin`: disable CPU core pinning for the benchmark runner

Sweep and profiling helpers:

```bash
python3 scripts/bench_sweep.py --format markdown
python3 scripts/bench_sweep.py --format csv > sweep.csv
bash scripts/profile_replace_flow.sh
BENCH_ONLY=replace_flip OUT_DIR=target/profiles/replace_flip bash scripts/profile_replace_flow.sh
```

The profiling helper writes artifacts to the selected output directory:

- `perf.stat.txt`
- `perf.report.txt`
- `perf.data`
- `<bench>.svg`

It requires access to Linux perf events; on locked-down hosts you may need a
lower `kernel.perf_event_paranoid` or root/`CAP_PERFMON`.

## Notes

- Prices are integer ticks.
- Resting order capacity is fixed at startup.
- If you need external order IDs, map them outside the engine and keep this core on opaque handles.
- The adapter layer is exposed as `MappedOrderBook<Id>` for service-side order ID tracking, where `Id: Hash + Eq + Copy`.
- `replace_limit` on the adapter is an in-place amend helper that preserves the external id.

```rust
use matching_engine::{BookConfig, MappedOrderBook, NoopSink, OrderBook, Side};

let book = OrderBook::new(BookConfig {
    min_price: 1,
    max_price: 100_000,
    max_orders: 1_000_000,
})?;
let mut engine = MappedOrderBook::new(book);
let mut sink = NoopSink;

engine.submit_limit(1001, Side::Buy, 10_000, 5, &mut sink)?;
engine.cancel(1001)?;
# Ok::<(), matching_engine::AdapterError>(())
```
