#!/usr/bin/env python3
from __future__ import annotations

import argparse
import csv
import json
import subprocess
import sys
from pathlib import Path
from typing import Iterable


ROOT = Path(__file__).resolve().parents[1]
CRITERION_ROOT = ROOT / "target" / "criterion"

CASES = [
    {
        "name": "narrow_band_qty1",
        "ops": 300_000,
        "min_price": 99,
        "max_price": 101,
        "qty": 1,
    },
    {
        "name": "wide_band_qty1",
        "ops": 300_000,
        "min_price": 1,
        "max_price": 100_000,
        "qty": 1,
    },
    {
        "name": "wide_band_qty64",
        "ops": 300_000,
        "min_price": 1,
        "max_price": 100_000,
        "qty": 64,
    },
]

BENCHES = [
    ("match_hot/core/direct", "match_hot", "core", "direct"),
    ("match_hot/adapter/mapped", "match_hot", "adapter", "mapped"),
    ("partial_fill/core/direct", "partial_fill", "core", "direct"),
    ("partial_fill/adapter/mapped", "partial_fill", "adapter", "mapped"),
    ("cancel_storm/core/direct", "cancel_storm", "core", "direct"),
    ("cancel_storm/adapter/mapped", "cancel_storm", "adapter", "mapped"),
    ("replace_flow/core/direct", "replace_flow", "core", "direct"),
    ("replace_flow/adapter/mapped", "replace_flow", "adapter", "mapped"),
]


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Run the three fixed benchmark sweeps and render CSV or Markdown."
    )
    parser.add_argument(
        "--format",
        choices=("markdown", "csv"),
        default="markdown",
        help="Output format for the summary table.",
    )
    parser.add_argument(
        "--no-pin",
        action="store_true",
        help="Pass --no-pin to the benchmark binary.",
    )
    return parser.parse_args()


def run_benchmark(case: dict[str, object], no_pin: bool) -> None:
    cmd = [
        "cargo",
        "bench",
        "--bench",
        "engine_bench",
        "--",
        "--ops",
        str(case["ops"]),
        "--min-price",
        str(case["min_price"]),
        "--max-price",
        str(case["max_price"]),
        "--qty",
        str(case["qty"]),
    ]
    if no_pin:
        cmd.append("--no-pin")

    print(
        f"[bench] {case['name']} ops={case['ops']} band={case['min_price']}..{case['max_price']} qty={case['qty']}",
        file=sys.stderr,
    )

    result = subprocess.run(
        cmd,
        cwd=ROOT,
        text=True,
        capture_output=True,
    )
    if result.returncode != 0:
        if result.stdout:
            print(result.stdout, file=sys.stderr)
        if result.stderr:
            print(result.stderr, file=sys.stderr)
        raise SystemExit(result.returncode)


def read_estimate(full_id: str) -> float:
    path = CRITERION_ROOT / full_id / "new" / "estimates.json"
    if not path.exists():
        raise FileNotFoundError(f"missing Criterion result: {path}")
    data = json.loads(path.read_text())
    return float(data["mean"]["point_estimate"])


def build_rows(cases: Iterable[dict[str, object]], no_pin: bool) -> list[dict[str, str]]:
    rows: list[dict[str, str]] = []
    for case in cases:
        run_benchmark(case, no_pin=no_pin)
        mean_by_bench = {
            full_id: read_estimate(full_id) for full_id, _, _, _ in BENCHES
        }
        for full_id, group, variant, layout in BENCHES:
            mean_ns = mean_by_bench[full_id]
            throughput_mops = float(case["ops"]) * 1_000.0 / mean_ns
            rows.append(
                {
                    "case": str(case["name"]),
                    "ops": str(case["ops"]),
                    "price_band": f"{case['min_price']}..{case['max_price']}",
                    "qty": str(case["qty"]),
                    "benchmark": full_id,
                    "group": group,
                    "variant": f"{variant}/{layout}",
                    "mean_ms": f"{mean_ns / 1_000_000.0:.3f}",
                    "throughput_mops": f"{throughput_mops:.3f}",
                }
            )
    return rows


def render_csv(rows: list[dict[str, str]]) -> None:
    writer = csv.DictWriter(sys.stdout, fieldnames=list(rows[0].keys()))
    writer.writeheader()
    writer.writerows(rows)


def render_markdown(rows: list[dict[str, str]]) -> None:
    headers = list(rows[0].keys())
    widths = {header: len(header) for header in headers}
    for row in rows:
        for header in headers:
            widths[header] = max(widths[header], len(row[header]))

    def render_row(row: dict[str, str]) -> str:
        cells = [row[header].ljust(widths[header]) for header in headers]
        return "| " + " | ".join(cells) + " |"

    header_row = "| " + " | ".join(header.ljust(widths[header]) for header in headers) + " |"
    separator = "| " + " | ".join("-" * widths[header] for header in headers) + " |"
    print(header_row)
    print(separator)
    for row in rows:
        print(render_row(row))


def main() -> None:
    args = parse_args()
    rows = build_rows(CASES, no_pin=args.no_pin)
    if args.format == "csv":
        render_csv(rows)
    else:
        render_markdown(rows)


if __name__ == "__main__":
    main()
