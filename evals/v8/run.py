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
from swarm import SWEEPS, WAVES, measure_load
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
    rows = {}

    def latency(label, series):
        values = [sorted(v) for v in series]
        rows[label] = {"p50_ms": median(map(median, values)) / 1e6}
        for q in (95, 99):
            rows[label][f"p{q}_ms"] = (
                median(v[math.ceil(q * len(v) / 100) - 1] for v in values) / 1e6
            )

    if case in SWEEPS:
        if case in WAVES:
            latency("park", [[v["park_ns"] for v in r["samples"]] for r in runs])
        ops = sorted({v["op"] for v in runs[0]["samples"]})
        for op in ops:
            latency(
                op,
                [[v["wall_ns"] for v in r["samples"] if v["op"] == op] for r in runs],
            )
        units = [len(r["samples"]) for r in runs]
    else:
        for phase, seq in runs[0]["samples"].items():
            if len(seq) > 1 and case != "sessions":
                latency(
                    phase,
                    [[v["wall_ns"] for v in r["samples"][phase][1:]] for r in runs],
                )
        if runs[0]["cycle_wall_ns"]:
            latency("cycle", [r["cycle_wall_ns"][1:] for r in runs])
        units = [
            len(r["cycle_wall_ns"]) or sum(map(len, r["samples"].values()))
            for r in runs
        ]
    process = {}
    if case != "sessions":
        process["ops_s"] = median(
            n * 1e9 / r["elapsed_ns"] for n, r in zip(units, runs, strict=True)
        )
        process["cpu_ms_op"] = median(
            r["cpu_s"] * 1000 / n for n, r in zip(units, runs, strict=True)
        )

    # Never sum process high-water marks: they need not coincide.
    def peak(run):
        return max(
            m.get("peak_bytes", m["rss_bytes"])
            for key, m in run["memory"].items()
            if key not in ("closed", "retired", "back_1")
            and not (case == "mixed" and key.startswith("idle_"))
        )

    process["peak_rss_mib"] = median(map(peak, runs)) / 2**20
    rows["process"] = process
    return rows


def report(case, results):
    for label, rows in results.items():
        for phase, metrics in rows.items():
            values = " ".join(f"{key}={value:.4g}" for key, value in metrics.items())
            print(f"{case}/{phase} {label} {values}")


async def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--baseline", required=True, type=Path, help="Reference codex-code-mode-host"
    )
    parser.add_argument(
        "--candidate", type=Path, help="Second host for alternating A/B runs"
    )
    names = [*CASES, *SWEEPS]
    parser.add_argument("--cases", choices=names, nargs="+", default=names)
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
        "schema": 3,
        "started_utc": now.isoformat(),
        "smoke": args.smoke,
        "pairs": pairs,
        "platform": platform.platform(),
        "cpu": cpu,
        "logical_cpus": os.cpu_count(),
        "python": platform.python_version(),
        "suite_sha256": {
            p.name: sha256(p)
            for p in (
                Path(__file__),
                HERE / "host.py",
                HERE / "workloads.py",
                HERE / "swarm.py",
                PROTO,
            )
        },
        "binary_sha256": {label: sha256(path) for label, path in paths.items()},
        "runs": [],
        "summary": {},
    }
    if args.smoke:
        print("SMOKE ONLY — do not use for performance comparisons")
    for case in args.cases:
        for size in SWEEPS.get(case, (None,)):
            point = f"{case}/{size}" if size is not None else case
            by_label = {label: [] for label in paths}
            for pair in range(pairs):
                order = paths if pair % 2 == 0 else reversed(paths)
                for label in order:
                    print(
                        f"{point} {pair + 1}/{pairs} {label}",
                        file=sys.stderr,
                        flush=True,
                    )
                    # Read the entire executable before each launch, symmetrically warming the file cache.
                    if sha256(paths[label]) != record["binary_sha256"][label]:
                        raise ValueError(f"{label} binary changed during evaluation")
                    if size is None:
                        run = await measure(paths[label], case, args.smoke)
                    else:
                        run = await measure_load(paths[label], case, size, args.smoke)
                    record["runs"].append(
                        {"case": point, "pair": pair + 1, "label": label, **run}
                    )
                    by_label[label].append(run)
            if case in SWEEPS:
                # Match ordered work per lane, not completion order across lanes.
                def schedule(run):
                    lanes = {}
                    for sample in run["samples"]:
                        key = (sample["lane"], sample.get("slot"))
                        lanes.setdefault(key, []).append(
                            (sample["op"], sample.get("scheduled_ns"))
                        )
                    return lanes

                reference = schedule(by_label["baseline"][0])
                if any(
                    schedule(r) != reference for runs in by_label.values() for r in runs
                ):
                    raise ValueError(f"Different schedules for {point}")
            results = {label: summarize(case, runs) for label, runs in by_label.items()}
            record["summary"][point] = results
            report(point, results)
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
