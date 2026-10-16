#!/usr/bin/env python3
"""Print total and per-tag metrics for a yivacy-harness evaluation report."""

from __future__ import annotations

import argparse
import json
import math
from collections import defaultdict
from pathlib import Path
from typing import Any


def percentile(values: list[float], quantile: float) -> float:
    if not values:
        return 0.0
    ordered = sorted(values)
    return ordered[max(0, math.ceil(len(ordered) * quantile) - 1)]


def group_metrics(rows: list[dict[str, Any]]) -> dict[str, Any]:
    ranks = [row["expected_rank"] for row in rows]
    return {
        "queries": len(rows),
        "top1": sum(rank is not None and rank <= 1 for rank in ranks),
        "top3": sum(rank is not None and rank <= 3 for rank in ranks),
        "top5": sum(rank is not None and rank <= 5 for rank in ranks),
        "recalled": sum(rank is not None for rank in ranks),
        "refresh_max_p50_ms": percentile([row["refresh_max_ms"] for row in rows], 0.50),
        "refresh_max_p95_ms": percentile([row["refresh_max_ms"] for row in rows], 0.95),
        "refresh_max_max_ms": max((row["refresh_max_ms"] for row in rows), default=0.0),
        "query_elapsed_p50_ms": percentile([row["elapsed_ms"] for row in rows], 0.50),
        "query_elapsed_p95_ms": percentile([row["elapsed_ms"] for row in rows], 0.95),
    }


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("report", type=Path)
    args = parser.parse_args()
    report = json.loads(args.report.read_text(encoding="utf-8"))
    groups: dict[str, list[dict[str, Any]]] = defaultdict(list)
    for result in report["results"]:
        groups[result["tag"]].append(result)

    metrics = {
        "report": args.report.as_posix(),
        "dictionary_rows": report["dictionary_rows"],
        "incremental": report["incremental"],
        "total": group_metrics(report["results"]),
        "per_tag": {tag: group_metrics(rows) for tag, rows in sorted(groups.items())},
        "per_refresh_latency_ms": {
            "p50": report["refresh_p50_ms"],
            "p95": report["refresh_p95_ms"],
            "p99": report["refresh_p99_ms"],
            "max": report["refresh_max_ms"],
            "refreshes": report["refresh_count"],
        },
    }
    print(json.dumps(metrics, ensure_ascii=False, indent=2))
    print("\nTag metrics: counts and rates; case-refresh-p95 is the p95 of each query's slowest refresh")
    print("tag\tqueries\ttop1\ttop3\ttop5\trecall\tcase-refresh-p95-ms")
    for tag, values in [("TOTAL", metrics["total"]), *metrics["per_tag"].items()]:
        denominator = max(1, values["queries"])
        print(
            f"{tag}\t{values['queries']}\t"
            f"{values['top1']}/{denominator} ({values['top1'] / denominator:.1%})\t"
            f"{values['top3']}/{denominator} ({values['top3'] / denominator:.1%})\t"
            f"{values['top5']}/{denominator} ({values['top5'] / denominator:.1%})\t"
            f"{values['recalled']}/{denominator} ({values['recalled'] / denominator:.1%})\t"
            f"{values['refresh_max_p95_ms']:.3f}"
        )
    latency = metrics["per_refresh_latency_ms"]
    print(
        "all individual refreshes: "
        f"p50={latency['p50']:.3f} ms p95={latency['p95']:.3f} ms "
        f"p99={latency['p99']:.3f} ms max={latency['max']:.3f} ms "
        f"({latency['refreshes']} refreshes)"
    )


if __name__ == "__main__":
    main()
