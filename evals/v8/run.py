# /// script
# requires-python = ">=3.11,<3.15"
# dependencies = [
#     "grpcio==1.86.0",
#     "grpcio-tools==1.86.0",
#     "protobuf==7.37.0",
#     "psutil==7.2.2",
#     "typing-extensions==4.16.0",
# ]
# ///
"""Measure the Code Mode host. See README.md for measurement and comparison rules."""

import argparse
import asyncio
import hashlib
import json
import math
import os
import platform
import subprocess
import sys
from datetime import datetime, timezone
from pathlib import Path
from statistics import median

from host import PROTO, measure
from workloads import CASES

HERE = Path(__file__).resolve().parent


def sha256(path):
    with path.open("rb") as file:
        return hashlib.file_digest(file, "sha256").hexdigest()


def summarize(case, runs):
    if case == "timer":
        return {
            "checks": {
                key: sum(run["checks"][f"{key}_{i}"] for run in runs for i in range(3))
                for key in ("throw", "output", "write")
            }
            | {"trials": 3 * len(runs)}
        }
    summary = {}
    for phase, samples in runs[0]["samples"].items():
        # Keep setup for load and mixed in the raw results only.
        if len(samples) == 1 or case == "sessions":
            continue
        times = [run["samples"][phase] for run in runs]
        warm = [sorted(cell["host_ns"] for cell in cells[1:]) for cells in times]
        summary[phase] = {
            "first_ms": median(cells[0]["host_ns"] for cells in times) / 1e6,
            "host_ms": median(map(median, warm)) / 1e6,
            "p95_ms": median(t[math.ceil(0.95 * len(t)) - 1] for t in warm) / 1e6,
            "wall_ms": median(
                median(c["wall_ns"] for c in cells[1:]) for cells in times
            )
            / 1e6,
        }
        if not summary[phase]["host_ms"]:
            raise ValueError(f"No usable host timing for {phase}")
    end = next(reversed(runs[0]["samples"]))
    if case == "sessions":
        end = "live_64"
    elif case == "sustained":
        end = "sustained"
    summary["process"] = {"cpu_ms": median(run["cpu_s"] for run in runs) * 1000}
    if runs[0]["cycle_wall_ns"]:
        summary["process"]["cycle_wall_ms"] = (
            median(median(r["cycle_wall_ns"][1:]) for r in runs) / 1e6
        )
    points = [end, "allocate", "retired", "idle_0.5s", "idle_0.65s", "idle_32s"]
    if case == "sessions":
        points = [
            "live_1",
            "live_8",
            "live_32",
            "live_33",
            "live_64",
            "back_1",
            "closed",
        ]
    for point in points:
        if point not in runs[0]["memory"]:
            continue
        for key in runs[0]["memory"][point]:
            if key == "threads" and case in ("sessions", "lifecycle", "sustained"):
                summary["process"][f"{point}_threads"] = median(
                    run["memory"][point][key] for run in runs
                )
            if not key.endswith("_bytes") or (point != end and key == "peak_bytes"):
                continue
            label = key.removesuffix("_bytes") + "_mib"
            if point != end or (case == "sessions" and key != "peak_bytes"):
                label = f"{point}_{label}"
            summary["process"][label] = (
                median(run["memory"][point][key] for run in runs) / 2**20
            )
    return summary


def report(case, results):
    if case == "timer":
        for label, result in results.items():
            c = result["checks"]
            print(
                case,
                label,
                *(
                    f"{key}={c[key]}/{c['trials']}"
                    for key in ("throw", "output", "write")
                ),
            )
        return
    for phase, metrics in results["baseline"].items():
        label = case if phase in (case, "process") else f"{case}/{phase}"
        for metric, before in metrics.items():
            row = f"{label:18} {metric:22} {before:10.3f}"
            if "candidate" in results:
                after = results["candidate"][phase][metric]
                if not before or (not after and metric.endswith("_ms")):
                    change = "n/a"
                elif metric.endswith(("_mib", "_threads")):
                    change = f"{after / before - 1:+.1%}"
                else:
                    change = f"{before / after:.2f}x"
                row += f" {after:10.3f} {change:>9}"
            print(row)


async def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--baseline", required=True, type=Path, help="Reference codex-code-mode-host"
    )
    parser.add_argument(
        "--candidate", type=Path, help="Second host for alternating A/B runs"
    )
    parser.add_argument("--cases", choices=CASES, nargs="+", default=list(CASES))
    group = parser.add_mutually_exclusive_group()
    group.add_argument(
        "--pairs", type=int, default=4, help="Even repetitions per binary (default: 4)"
    )
    group.add_argument(
        "--smoke",
        action="store_true",
        help="Short wiring check, not performance evidence",
    )
    parser.add_argument(
        "--output",
        type=Path,
        help="New report file (default: results/<timestamp>.json)",
    )
    args = parser.parse_args()
    if sys.platform not in ("linux", "darwin"):
        parser.error("Use a Linux or macOS host")
    if args.pairs < 2 or args.pairs % 2:
        parser.error("--pairs must be positive and even to balance launch order")
    if len(set(args.cases)) != len(args.cases):
        parser.error("Duplicate case")
    paths = {"baseline": args.baseline.resolve(strict=True)}
    if args.candidate:
        paths["candidate"] = args.candidate.resolve(strict=True)
    now = datetime.now(timezone.utc)
    output = args.output or HERE / "results" / f"{now:%Y%m%dT%H%M%SZ}.json"
    output.parent.mkdir(exist_ok=True, parents=True)
    if output.exists():
        parser.error(f"Refusing to overwrite {output}")
    cpu = platform.processor()
    if sys.platform == "linux":
        cpu = next(
            (
                line.split(":", 1)[1].strip()
                for line in Path("/proc/cpuinfo").read_text().splitlines()
                if line.startswith("model name")
            ),
            cpu,
        )
    elif sys.platform == "darwin":
        cpu = subprocess.check_output(
            ["sysctl", "-n", "machdep.cpu.brand_string"], text=True
        ).strip()
    pairs = 1 if args.smoke else args.pairs
    record = {
        "schema": 2,
        "started_utc": now.isoformat(),
        "smoke": args.smoke,
        "pairs": pairs,
        "platform": platform.platform(),
        "cpu": cpu,
        "logical_cpus": os.cpu_count(),
        "python": platform.python_version(),
        "suite_sha256": {
            p.name: sha256(p)
            for p in (Path(__file__), HERE / "host.py", HERE / "workloads.py", PROTO)
        },
        "binary_sha256": {label: sha256(path) for label, path in paths.items()},
        "runs": [],
        "summary": {},
    }
    if args.smoke:
        print("SMOKE ONLY — do not use for performance comparisons")
    print(
        f"{'case':18} {'metric':22} {'baseline':>10}"
        + ("  candidate    change" if args.candidate else "")
    )
    for case in args.cases:
        by_label = {label: [] for label in paths}
        for pair in range(pairs):
            order = paths if pair % 2 == 0 else reversed(paths)
            for label in order:
                print(f"{case} {pair + 1}/{pairs} {label}", file=sys.stderr, flush=True)
                # Read the entire executable before each launch, symmetrically warming the file cache.
                if sha256(paths[label]) != record["binary_sha256"][label]:
                    raise ValueError(f"{label} binary changed during evaluation")
                run = await measure(paths[label], case, args.smoke)
                record["runs"].append(
                    {"case": case, "pair": pair + 1, "label": label, **run}
                )
                by_label[label].append(run)
        results = {label: summarize(case, runs) for label, runs in by_label.items()}
        record["summary"][case] = results
        report(case, results)
    with output.open("x") as file:
        json.dump(record, file, indent=2, allow_nan=False)
        file.write("\n")
    print(f"Saved {output}")
    failed = [
        f"{r['label']} pair {r['pair']}: {', '.join(k for k, ok in r['checks'].items() if not ok)}"
        for r in record["runs"]
        if not all(r["checks"].values())
    ]
    if failed:
        sys.exit("Timer correctness failure:\n" + "\n".join(failed))


if __name__ == "__main__":
    asyncio.run(main())
