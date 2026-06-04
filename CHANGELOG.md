# Changelog

## v0.1.0 - 2026-06-04

Initial public baseline for the matching engine project.

### Added

- Rust limit-order matching core with fixed price ladders and FIFO queues per level.
- Preallocated order pool with opaque handles for cancel and modify operations.
- Adapter layer for mapping external order IDs to internal engine handles.
- Benchmark suite covering hot matching, partial fill, cancel storm, replace flow, and replace flip scenarios.
- Standalone `tps` driver for throughput and perf profiling.
- Profiling artifacts and reporting helpers for `perf stat`, `perf report`, and flamegraphs.

### Notes

- The project is focused on the matching core rather than full exchange or banking back-office workflows.
- Performance verification uses a split warmup and measurement path in `tps` to keep profiling noise low.

