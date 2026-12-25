#!/usr/bin/env python3
"""Train the three v3 function lists from a trusted unstripped package."""

import argparse
import os
import shlex
import shutil
import subprocess
import sys
from pathlib import Path
from tempfile import TemporaryDirectory

from run import BINARIES, IDLE, workload

ROOT = Path(__file__).resolve().parents[2]
HOST_CASES = (
    "command_dynamic",
    "parallel_dynamic",
    "search_then_call",
    "rows",
    "save",
    "timer",
    "interleave",
    "arithmetic",
)


def qemu_command(qemu, argv0, trace):
    return [qemu, "-cpu", "max", "-0", argv0, "-d", "in_asm", "-D", f"{trace}.%d"]


def largest_trace(trace):
    files = list(trace.parent.glob(f"{trace.name}.*"))
    if not files:
        raise RuntimeError(f"QEMU wrote no trace for {trace.name}")
    return max(files, key=lambda p: p.stat().st_size)


def train(package, dest, qemu, work):
    traces = {name: {} for name in BINARIES}
    # Keep history-only code after the shorter CLI workloads, but include it
    # in the same list that also protects code from outlining.
    for case in (*[name for name in IDLE if name != "history"], "history"):
        if case == "exec-server":
            name, argv0, shots = (
                "codex-exec-server",
                "sen-exec-server",
                ("idle", "request"),
            )
        else:
            name, argv0, shots = "codex", "sen", (case,)
        for shot in shots:
            trace = work / f"{name}-{shot}"
            print(f"Trace {name} / {shot}", flush=True)
            workload(
                package,
                case,
                history_idle=2,
                prefix=qemu_command(qemu, argv0, trace),
                executor_idle_only=case == "exec-server" and shot == "idle",
            )
            traces[name][shot] = largest_trace(trace)

    # Keep the host exercise on its real gRPC driver, one smoke run per case so
    # membership is by workload (not by how many processes a case started).
    host = package / "bin/codex-code-mode-host"
    runner, home = work / "host-runner", work / "host-home"
    home.mkdir()
    (home / ".codex").mkdir()
    for case in HOST_CASES:
        trace = work / f"codex-code-mode-host-{case}"
        command = [*qemu_command(qemu, "sen-code-mode-host", trace), str(host)]
        runner.write_text(
            "#!/bin/sh\n"
            + f"export HOME={shlex.quote(str(home))} "
            + f"CODEX_HOME={shlex.quote(str(home / '.codex'))}\n"
            + f'exec {shlex.join(command)} "$@"\n'
        )
        runner.chmod(0o700)
        subprocess.run(
            [
                "uv",
                "run",
                "--offline",
                "--script",
                ROOT / "evals/v8/run.py",
                "--baseline",
                runner,
                "--smoke",
                "--cases",
                case,
                "--output",
                work / f"v8-{case}.json",
            ],
            check=True,
            env={**os.environ, "CODEX_HOME": str(home / ".codex")},
        )
        traces[host.name][case] = largest_trace(trace)

    for name in BINARIES:
        subprocess.run(
            [
                sys.executable,
                ROOT / "scripts/pgo/v3_layout.py",
                package / "bin" / name,
                work / f"{name}.order",
                *(f"{case}={path}" for case, path in traces[name].items()),
            ],
            check=True,
        )
    dest.mkdir(mode=0o700)
    for name in BINARIES:
        shutil.copyfile(work / f"{name}.order", dest / f"{name}.order")


def main():
    if not __debug__:
        raise SystemExit("Run without -O so the fixture checks are enabled")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--package", required=True, type=Path, help="Unstripped, native v3 package"
    )
    parser.add_argument(
        "--output", required=True, type=Path, help="New directory for all three lists"
    )
    parser.add_argument(
        "--qemu", default="qemu-x86_64", help="QEMU user-mode binary or path"
    )
    args = parser.parse_args()
    if args.output.exists():
        parser.error(f"Refusing to overwrite {args.output}")
    qemu = shutil.which(args.qemu)
    if not qemu or not all(shutil.which(exe) for exe in ("llvm-nm", "uv")):
        parser.error(
            "Require qemu-x86_64, llvm-nm and uv (with evals/v8 dependencies cached)"
        )
    package = args.package.resolve(strict=True)
    with TemporaryDirectory(prefix=".sen-footprint-train-", dir=Path.home()) as tmp:
        train(package, args.output, qemu, Path(tmp))
    print(f"Saved function orders in {args.output}")


if __name__ == "__main__":
    main()
