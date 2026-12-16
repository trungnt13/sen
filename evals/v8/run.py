# /// script
# requires-python = ">=3.11,<3.15"
# dependencies = [
#     "grpcio==1.86.0", "grpcio-tools==1.86.0", "protobuf==7.37.0",
#     "psutil==7.2.2", "typing-extensions==4.16.0"
# ]
# ///
"""Measure Code Mode hosts. Default: two pairs, two minutes per soak."""

import argparse
import asyncio
import fcntl
import hashlib
import json
import os
import platform
import re
import subprocess
import sys
from collections import defaultdict
from contextlib import AsyncExitStack, suppress
from datetime import UTC, datetime
from itertools import count
from pathlib import Path
from statistics import mean, median
from tempfile import NamedTemporaryFile
from time import monotonic

from host import PROTO, clock, host, require
from swarm import SWEEPS, core, swarm
from workloads import CASES

HERE = Path(__file__).resolve().parent


def sha256(path):
    with path.open("rb") as file:
        return hashlib.file_digest(file, "sha256").hexdigest()


def proc_bytes(proc, filename):
    data = Path(f"/proc/{proc.pid}/{filename}").read_text()
    fields = re.findall(r"^(\w+):\s+(\d+) kB$", data, re.M)
    return {k: int(v) * 1024 for k, v in fields}


class Recorder:
    def __init__(self, procs, case):
        self.procs, self.case, self.opened = procs, case, clock()
        self.memory = {}

    def cpu(self):
        return sum(t.user + t.system for t in (p.cpu_times() for p in self.procs))

    def snapshot(self, key, **entry):
        self.memory[key] = entry
        procs, case = self.procs, self.case
        entry["threads"] = sum(p.num_threads() for p in procs)
        if sys.platform == "linux":
            pages = [proc_bytes(p, "status") for p in procs]
            entry["rss_bytes"] = sum(m["VmRSS"] for m in pages)
            page = pages[0]
            for kind in ("Anon", "File", "Shmem"):
                entry[kind.lower() + "_bytes"] = sum(m["Rss" + kind] for m in pages)
            if case != "multi_host":
                entry["peak_bytes"] = page["VmHWM"]
            elif key in ("open", "end", "closed"):
                with suppress(PermissionError, FileNotFoundError):
                    pss = (proc_bytes(p, "smaps_rollup")["Pss"] for p in procs)
                    entry["pss_bytes"] = sum(pss)
        else:
            entry["rss_bytes"] = sum(p.memory_info().rss for p in procs)
        if case in SWEEPS:
            entry["offset_ns"] = clock() - self.opened
        return entry

    async def monitor(self):
        for i in count(1):
            await asyncio.sleep(30 if self.case == "long_soak" else 0.05)
            self.snapshot(f"sample_{i}")

    async def idle(self, delay, since):
        await asyncio.sleep(max(0, delay + since - monotonic()))
        point = self.snapshot(f"idle_{delay}s", elapsed_s=monotonic() - since)
        if self.case == "mixed" and sys.platform == "linux":
            maps = self.procs[0].memory_maps(grouped=False)
            point["exec_bytes"] = sum(
                m.rss for m in maps if "x" in m.perms and m.path.startswith("/")
            )

    def start(self):
        self.snapshot("open")
        self.before, self.started = self.cpu(), clock()
        return self.started

    def finish(self, samples, checks, **extra):
        elapsed, used = clock() - self.started, self.cpu() - self.before
        elapsed -= sum(round(x.get("elapsed_s", 0) * 1e9) for x in self.memory.values())
        self.snapshot("end")
        extra.update(samples=samples, checks=checks, memory=self.memory)
        return dict(extra, elapsed_ns=elapsed, cpu_s=used)


async def measure(binary, case, size, config):
    async with AsyncExitStack() as stack:
        n = size if case == "multi_host" else 1
        servers = [await stack.enter_async_context(host(binary)) for _ in range(n)]
        stubs, procs = zip(*servers)
        rec = Recorder(procs, case)
        if size is None:
            return await core(rec, stubs[0], config["smoke"])
        return await swarm(rec, stubs, size, config["smoke"], config["soak_seconds"])


def loaded_samples(run):
    for k, v in run["memory"].items():
        if k not in ("closed", "retired", "back_1") and not (
            run["case"] == "mixed" and k.startswith("idle_")
        ):
            yield v


def schedule(run):
    samples = run["samples"]
    if isinstance(samples, dict):
        return {k: len(v) for k, v in samples.items()}
    lanes = defaultdict(list)
    for t in samples:
        lane = t["lane"], t.get("slot")
        lanes[lane].append(
            (t["op"], t.get("scheduled_ns"), t.get("ordinal"), t.get("wave"))
        )
    return lanes


def actions(run):
    samples = run["samples"]
    if isinstance(samples, dict):
        for op, seq in samples.items():
            for i, t in enumerate(seq):
                yield op + (".first" if i == 0 else ".rest"), t
        return
    for t in samples:
        if "host_ns" not in t:
            continue  # open/check/close has no single host envelope
        op = t["op"]
        if "ordinal" in t:
            op += ".odd" if t["ordinal"] % 2 else ".even"
        if "park_ns" in t:
            yield "park", dict(host_ns=t["park_host_ns"], wall_ns=t["park_ns"])
            op += ".first" if t["slot"] == 0 else ".overlap"
        yield op, t


def details(runs):
    # Only means of matched samples are additive, not percentiles.
    times = defaultdict(list)
    memory = defaultdict(list)
    dispatch = defaultdict(lambda: dict(before=0, during=0, after=0))
    for run in runs:
        for op, t in actions(run):
            rpc = t.get("rpc_ns", t["wall_ns"])
            times[op].append((t["host_ns"], rpc - t["host_ns"], t["wall_ns"] - rpc))
            if "release_windows" in run and "scheduled_ns" in t:
                window = run["release_windows"][t["wave"]]
                if t["offset_ns"] < window["start_ns"]:
                    dispatch[op]["before"] += 1
                elif t["offset_ns"] < window["end_ns"]:
                    dispatch[op]["during"] += 1
                else:
                    dispatch[op]["after"] += 1
        for key in ("open", "end", "closed"):
            memory[key].append(run["memory"][key])
        memory["loaded"].append(max(loaded_samples(run), key=lambda m: m["rss_bytes"]))

    mean_ms = {}
    for op, rows in times.items():
        host, outside, extra = zip(*rows)
        mean_ms[op] = dict(
            n=len(rows),
            host=mean(host) / 1e6,
            outside_host=mean(outside) / 1e6,
            outside_rpc=mean(extra) / 1e6,
        )
    mean_mib = {
        key: {
            kind: mean(m[kind + "_bytes"] for m in rows) / 2**20
            for kind in ("rss", "anon", "file", "shmem")
            if kind + "_bytes" in rows[0]
        }
        for key, rows in memory.items()
    }
    out = dict(mean_ms=mean_ms, mean_mib=mean_mib)
    if dispatch:
        out["foreground_dispatch"] = dispatch
    return out


def summarize(case, runs):
    if case == "timer":
        totals = {"trials": 3 * len(runs)}
        for key in ("throw", "output", "write"):
            totals[key] = sum(r["checks"][f"{key}_{i}"] for r in runs for i in range(3))
        return {"checks": totals}
    metrics = defaultdict(list)
    for r in runs:
        samples = r["samples"]
        times = defaultdict(list)
        if case in SWEEPS:
            units = len(samples)
            for t in samples:
                if "park_ns" in t:
                    times["park"].append(t["park_ns"])
                times[t["op"]].append(t["wall_ns"])
        else:
            cycles = r["cycle_wall_ns"]
            units = len(cycles) or sum(map(len, samples.values()))
            if cycles:
                times["cycle"] = cycles[1:]
            for op, seq in samples.items():
                if len(seq) > 1 and case != "sessions":
                    times[op] = [t["wall_ns"] for t in seq[1:]]
        for op, series in times.items():
            v = sorted(series)
            metrics[op, "p50_ms"].append(median(v))
            for q in (95, 99):
                rank = (q * len(v) - 1) // 100
                metrics[op, f"p{q}_ms"].append(v[rank])
        if case != "sessions":
            metrics["process", "ops_s"].append(units * 1e9 / r["elapsed_ns"])
            metrics["process", "cpu_ms_op"].append(r["cpu_s"] * 1000 / units)
        peak = max(v.get("peak_bytes", v["rss_bytes"]) for v in loaded_samples(r))
        metrics["process", "peak_rss_mib"].append(peak / 2**20)
    rows = defaultdict(dict)
    for (op, key), series in metrics.items():
        require(len(series) == len(runs), "Missing measurement")
        rows[op][key] = median(series) / (1 if op == "process" else 1e6)
    return rows


def sync(file, item):
    file.write(json.dumps(item, allow_nan=False).encode() + b"\n")
    file.flush()
    os.fsync(file.fileno())


async def evaluate(config, paths, journal, runs):
    pairs = config["pairs"]
    index, summary, breakdown = 0, {}, {}
    points = ((c, n) for c in config["cases"] for n in SWEEPS.get(c, (None,)))
    for case, size in points:
        point = case if size is None else f"{case}/{size}"
        groups, reference = defaultdict(list), None
        for pair in range(1, pairs + 1):
            for label in paths if pair % 2 else reversed(paths):
                key = dict(case=point, pair=pair, label=label)
                if index == len(runs):
                    print(f"{point} {pair}/{pairs} {label}", file=sys.stderr)
                    binary = paths[label]
                    expected = config["binary_sha256"][label]
                    require(sha256(binary) == expected, f"{label} binary changed")
                    key["started_utc"] = datetime.now(UTC).isoformat()
                    run = key | await measure(binary, case, size, config)
                    sync(journal, run)
                    runs.append(run)
                run = runs[index]
                require(key.items() <= run.items(), "Unexpected checkpoint order")
                lanes = schedule(run)
                require(reference in (None, lanes), "Different schedules: " + point)
                reference = lanes
                groups[label].append(run)
                index += 1
        summary[point], breakdown[point] = {}, {}
        for label, group in groups.items():
            rows = summary[point][label] = summarize(case, group)
            info = breakdown[point][label] = details(group)
            dispatch = info.get("foreground_dispatch", {})
            for op, row in rows.items():
                values = " ".join(f"{k}={v:.4g}" for k, v in row.items())
                if op in dispatch:
                    counts = dispatch[op]
                    values += (
                        f" scheduled={op} dispatch_before/during/after="
                        f"{counts['before']}/{counts['during']}/{counts['after']}"
                    )
                print(f"{point}/{op} {label} {values}")
    require(index == len(runs), "Extra checkpoint records")
    return summary, breakdown


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--baseline", required=True, type=Path)
    parser.add_argument("--candidate", type=Path, help="Second host for A/B runs")
    names = [*CASES, *SWEEPS]
    parser.add_argument("--cases", choices=names, nargs="+", default=names)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--pairs", type=int, default=2, help="Even runs per binary")
    mode.add_argument("--full", action="store_true", help="4 pairs, 10 min/soak")
    mode.add_argument("--smoke", action="store_true", help="Wiring check only")
    dest = parser.add_mutually_exclusive_group()
    dest.add_argument("--output", type=Path, help="New JSON report")
    dest.add_argument("--resume", type=Path, help="Resume OUTPUT.partial")
    args = parser.parse_args()
    if args.pairs < 2 or args.pairs % 2:
        parser.error("--pairs must be positive and even")
    if len(set(args.cases)) != len(args.cases):
        parser.error("Duplicate case")
    builds = dict(baseline=args.baseline, candidate=args.candidate)
    paths = {k: p.resolve(strict=True) for k, p in builds.items() if p}
    now = datetime.now(UTC)
    default = HERE / "results" / f"{now:%Y%m%dT%H%M%SZ}.json"
    output = args.resume or args.output or default
    output.parent.mkdir(exist_ok=True, parents=True)
    partial = output.with_name(output.name + ".partial")
    if output.exists():
        parser.error(f"Refusing to overwrite {output}")
    if args.resume and not partial.is_file():
        parser.error(f"No checkpoint at {partial}")
    if not args.resume and partial.exists():
        parser.error(f"Checkpoint exists; use --resume {output}")
    if sys.platform == "linux":
        info = Path("/proc/cpuinfo").read_text()
        model = re.search(r"^model name\s*:\s*(.+)", info, re.M)
        cpu = model[1].strip() if model else platform.processor()
    elif sys.platform == "darwin":
        cmd = ["sysctl", "-n", "machdep.cpu.brand_string"]
        cpu = subprocess.check_output(cmd, text=True).strip()
    else:
        parser.error("Use Linux or macOS")
    pairs, seconds = (4, 600) if args.full else (args.pairs, 120)
    if args.smoke:
        print("SMOKE ONLY — do not use for performance comparisons")
        pairs, seconds = 1, 1
    config = dict(schema=4, cases=args.cases, smoke=args.smoke, pairs=pairs)
    config.update(soak_seconds=seconds, cpu=cpu, logical_cpus=os.cpu_count())
    config.update(platform=platform.platform(), python=platform.python_version())
    files = [HERE / name for name in ("run.py", "host.py", "swarm.py", "workloads.py")]
    config["suite_sha256"] = {p.name: sha256(p) for p in [*files, PROTO]}
    config["binary_sha256"] = {k: sha256(p) for k, p in paths.items()}
    with partial.open("r+b" if args.resume else "x+b") as journal:
        try:
            fcntl.flock(journal, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            parser.error(f"Checkpoint in use: {partial}")
        runs = []
        if args.resume:
            line = journal.readline()
            require(line.endswith(b"\n"), "Incomplete checkpoint header")
            header = json.loads(line)
            config["started_utc"] = header["started_utc"]
            require(header == config, "Checkpoint does not match settings or inputs")
            while line := journal.readline():
                if not line.endswith(b"\n"):
                    journal.seek(-len(line), os.SEEK_CUR)
                    journal.truncate()
                    break
                runs.append(json.loads(line))
        else:
            config["started_utc"] = now.isoformat()
            sync(journal, config)
        print(f"Output: {output} ({len(runs)} runs restored)", file=sys.stderr)
        summary, breakdown = asyncio.run(evaluate(config, paths, journal, runs))
        # Publish only complete JSON without replacing an existing file.
        with NamedTemporaryFile(dir=output.parent) as file:
            sync(file, dict(config, runs=runs, summary=summary, details=breakdown))
            os.link(file.name, output)
        partial.unlink()
    print(f"Saved {output}")
    if not all(all(r["checks"].values()) for r in runs):
        sys.exit(f"Timer correctness failure; see {output}")


if __name__ == "__main__":
    main()
