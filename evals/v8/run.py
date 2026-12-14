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
import fcntl
import hashlib
import json
import math
import os
import platform
import subprocess
import sys
from datetime import UTC, datetime
from pathlib import Path
from statistics import median
from tempfile import NamedTemporaryFile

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


def checkpoint(file, item):
    file.write(json.dumps(item, allow_nan=False).encode() + b"\n")
    file.flush()
    os.fsync(file.fileno())


def restore(file, config):
    line = file.readline()
    if not line.endswith(b"\n"):
        raise SystemExit("Incomplete checkpoint header; start a new report")
    header = json.loads(line)
    started = header.pop("started_utc")
    if header != config:
        raise SystemExit(
            "Checkpoint does not match the cases, settings, host or inputs"
        )
    runs = []
    while line := file.readline():
        if not line.endswith(b"\n"):
            # Only a final, uncommitted write can be discarded.
            file.seek(-len(line), os.SEEK_CUR)
            file.truncate()
            break
        runs.append(json.loads(line))
    return started, runs


def main():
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
        "--pairs",
        type=int,
        default=2,
        help="Even repetitions per binary (default: 2, two-minute soak)",
    )
    group.add_argument(
        "--full", action="store_true", help="Four pairs and a ten-minute soak"
    )
    group.add_argument(
        "--smoke",
        action="store_true",
        help="Short wiring check, not performance evidence",
    )
    destination = parser.add_mutually_exclusive_group()
    destination.add_argument(
        "--output",
        type=Path,
        help="New report file (default: results/<timestamp>.json)",
    )
    destination.add_argument(
        "--resume",
        type=Path,
        metavar="OUTPUT",
        help="Continue OUTPUT.partial with the same inputs and options",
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
    now = datetime.now(UTC)
    output = (
        args.resume or args.output or HERE / "results" / f"{now:%Y%m%dT%H%M%SZ}.json"
    )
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
    pairs, soak_seconds = args.pairs, 120
    if args.full:
        pairs, soak_seconds = 4, 600
    elif args.smoke:
        pairs, soak_seconds = 1, 1
    config = {
        "schema": 3,
        "cases": args.cases,
        "soak_seconds": soak_seconds,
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
    }
    partial = output.with_name(output.name + ".partial")
    if not args.resume and partial.exists():
        parser.error(f"Checkpoint exists; use --resume {output}")
    if args.resume and not partial.is_file():
        parser.error(f"No checkpoint at {partial}")
    with partial.open("r+b" if args.resume else "x+b") as journal:
        try:
            fcntl.flock(journal, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            parser.error(f"Checkpoint in use: {partial}")
        if args.resume:
            started, completed = restore(journal, config)
        else:
            started, completed = now.isoformat(), []
            checkpoint(journal, dict(config, started_utc=started))
        print(f"Output: {output} ({len(completed)} runs restored)", file=sys.stderr)
        record = dict(config, started_utc=started, runs=[], summary={})
        asyncio.run(evaluate(paths, record, journal, completed))
        # Publish only a complete report, without replacing an existing file.
        with NamedTemporaryFile("w", dir=output.parent) as file:
            json.dump(record, file, indent=2, allow_nan=False)
            file.write("\n")
            file.flush()
            os.fsync(file.fileno())
            os.link(file.name, output)
        partial.unlink()
    print(f"Saved {output}")
    failed = [
        f"{r['label']} pair {r['pair']}: {', '.join(k for k, ok in r['checks'].items() if not ok)}"
        for r in record["runs"]
        if not all(r["checks"].values())
    ]
    if failed:
        sys.exit("Timer correctness failure:\n" + "\n".join(failed))


async def evaluate(paths, record, journal, completed):
    pairs = record["pairs"]
    smoke = record["smoke"]
    if smoke:
        print("SMOKE ONLY — do not use for performance comparisons")
    for case in record["cases"]:
        for size in SWEEPS.get(case, (None,)):
            point = f"{case}/{size}" if size is not None else case
            by_label = {label: [] for label in paths}
            for pair in range(pairs):
                order = paths if pair % 2 == 0 else reversed(paths)
                for label in order:
                    key = {"case": point, "pair": pair + 1, "label": label}
                    index = len(record["runs"])
                    if index < len(completed):
                        run = completed[index]
                        if any(run[k] != v for k, v in key.items()):
                            raise ValueError(f"Unexpected checkpoint order at {point}")
                    else:
                        print(
                            f"{point} {pair + 1}/{pairs} {label}",
                            file=sys.stderr,
                            flush=True,
                        )
                        # Warm the executable cache equally before each launch.
                        binary = paths[label]
                        if sha256(binary) != record["binary_sha256"][label]:
                            raise ValueError(
                                f"{label} binary changed during evaluation"
                            )
                        key["started_utc"] = datetime.now(UTC).isoformat()
                        if size is None:
                            result = await measure(binary, case, smoke)
                        else:
                            result = await measure_load(
                                binary, case, size, smoke, record["soak_seconds"]
                            )
                        run = key | result
                        checkpoint(journal, run)
                    record["runs"].append(run)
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
    if len(record["runs"]) < len(completed):
        raise ValueError("Unexpected extra checkpoint runs")


if __name__ == "__main__":
    main()
