#!/usr/bin/env python3
"""Train the v3 function lists from a trusted unstripped package."""

import argparse
import os
import shlex
import shutil
import subprocess
import sys
from pathlib import Path
from tempfile import TemporaryDirectory

from run import BINARIES, SERVER_CASES, workload

ROOT = Path(__file__).resolve().parents[2]
FOOTPRINT_CLI_CASES = ("app-idle", "turns", "children", "tui-idle", "exec", "history")
CLI_ORDER = (
    "foot-app-idle",
    "foot-turns",
    "team",
    "foot-children",
    "foot-tui-idle",
    "foot-exec",
    "foot-history",
    "sampling",
)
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
    return max(
        trace.parent.glob(f"{trace.name}.[0-9]*"), key=lambda p: p.stat().st_size
    )


def trace_scripted(package, qemu, work, name):
    scripted = work / name
    scripted.mkdir(mode=0o700)
    print(f"Trace codex / {name}", flush=True)
    # Only the synthetic project and trace directory need to be writable.
    home = Path.home()
    cmd = ["bwrap", "--die-with-parent", "--unshare-net", "--ro-bind", "/", "/"]
    cmd += ["--dev-bind", "/dev", "/dev", "--proc", "/proc", "--tmpfs", "/tmp"]
    cmd += ["--tmpfs", home / ".codex", "--bind", scripted, scripted]
    cmd += ["--ro-bind", package, package, "--chdir", scripted, "--"]
    driver = ROOT / (
        "scripts/pgo/workload/run.py"
        if name == "team"
        else "evals/footprint/sampling.py"
    )
    cmd += [sys.executable, driver, package]
    subprocess.run(cmd + qemu_command(qemu, "sen", scripted / name), check=True)
    return largest_trace(scripted / name)


def trace_cli(package, qemu, work, *, blocks=False):
    traces = {name: {} for name in BINARIES}
    cli = traces["codex"]
    if not blocks:
        for name in ("team", "sampling"):
            cli[name] = [trace_scripted(package, qemu, work, name)]

    for case in FOOTPRINT_CLI_CASES:
        trace = work / f"foot-{case}"
        print(f"Trace codex / {case}", flush=True)
        workload(package, case, history_idle=2, prefix=qemu_command(qemu, "sen", trace))
        cli[trace.name] = [largest_trace(trace)]

    executor = traces["codex-exec-server"]
    for shot in ("idle", "request"):
        executor[shot] = []
        for repeat in range(3 if blocks else 1):
            trace = work / f"codex-exec-server-{shot}-{repeat}"
            print(f"Trace codex-exec-server / {shot}", flush=True)
            workload(
                package,
                "exec-server",
                history_idle=2,
                prefix=qemu_command(qemu, "sen-exec-server", trace),
                executor_idle_only=shot == "idle",
            )
            executor[shot].append(largest_trace(trace))

    if blocks:
        del traces["codex-code-mode-host"]
        return traces

    traces["codex"] = {case: cli[case] for case in CLI_ORDER}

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
        traces[host.name][case] = [largest_trace(trace)]

    return traces


def trace_server(package, qemu, work):
    name = "codex-app-server"
    traces = {}
    for case in SERVER_CASES:
        trace = work / f"{name}-{case}"
        workload(
            package,
            case,
            history_idle=2,
            prefix=qemu_command(qemu, "sen", trace),
        )
        traces[case] = [largest_trace(trace)]
    return {name: traces}


def train(package, dest, work, traces, readobj=None, cli_order=None):
    suffix = "blocks" if readobj else "order"
    for name, cases in traces.items():
        subprocess.run(
            [
                sys.executable,
                ROOT / "scripts/pgo/v3_layout.py",
                package / "bin" / name,
                work / f"{name}.{suffix}",
                *(["--blocks", readobj] if readobj else []),
                *(
                    ["--bound-order", cli_order]
                    if name == "codex" and cli_order
                    else []
                ),
                *(f"{case}={path}" for case, paths in cases.items() for path in paths),
            ],
            check=True,
        )
    dest.mkdir(mode=0o700)
    for name in traces:
        shutil.copyfile(work / f"{name}.{suffix}", dest / f"{name}.{suffix}")


def main():
    if not __debug__:
        raise SystemExit("Run without -O so the fixture checks are enabled")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--package", required=True, type=Path, help="Unstripped, native v3 package"
    )
    parser.add_argument(
        "--output",
        required=True,
        type=Path,
        help="New directory for orders or block lists",
    )
    parser.add_argument(
        "--qemu", default="qemu-x86_64", help="QEMU user-mode binary or path"
    )
    parser.add_argument(
        "--blocks",
        metavar="LLVM_READOBJ",
        help="Train CLI and executor blocks from an unsplit build with block maps",
    )
    parser.add_argument(
        "--cli-order",
        type=Path,
        help="Measure coverage against the uncompressed codex-v3.order from this build",
    )
    args = parser.parse_args()
    if args.output.exists():
        parser.error(f"Refusing to overwrite {args.output}")
    qemu = shutil.which(args.qemu)
    package = args.package.resolve(strict=True)
    server = (package / "bin/codex-app-server").is_file()
    if args.cli_order and (server or args.blocks or not args.cli_order.is_file()):
        parser.error(
            "--cli-order needs a resolved order file and a CLI function training run"
        )
    if not qemu or not shutil.which("llvm-nm"):
        parser.error("Require qemu-x86_64 and llvm-nm")
    qemu = os.path.abspath(qemu)
    if not server and not args.blocks and not shutil.which("uv"):
        parser.error("Require uv with evals/v8 dependencies cached")
    with TemporaryDirectory(prefix=".sen-footprint-train-", dir=Path.home()) as tmp:
        work = Path(tmp)
        if server and args.blocks:
            parser.error("Block training needs the CLI package")
        traces = (
            trace_server(package, qemu, work)
            if server
            else trace_cli(package, qemu, work, blocks=bool(args.blocks))
        )
        train(package, args.output, work, traces, args.blocks, args.cli_order)
    print(f"Saved profiles in {args.output}")


if __name__ == "__main__":
    main()
