#!/usr/bin/env python3
"""Measure two trusted SEN packages on Linux with a local Responses fixture."""

import argparse
import base64
import fcntl
import hashlib
import json
import os
import platform
import pty
import queue
import re
import shutil
import signal
import statistics
import struct
import subprocess
import termios
import threading
import time
from collections import Counter, defaultdict
from contextlib import contextmanager, suppress
from pathlib import Path
from tempfile import TemporaryDirectory

from fixture import responses

BINARIES = ("codex", "codex-exec-server", "codex-code-mode-host")
SERVER_CASES = ("app-idle", "turns", "children", "history")
IDLE = {
    "app-idle": "initialized",
    "turns": "finished",
    "children": "children",
    "history": "idle-loaded",
    "tui-idle": "idle",
    "exec": "awaiting-model",
    "exec-server": "idle",
}
KIB = re.compile(r"^(\w+):\s+(\d+) kB$", re.MULTILINE)
HISTORY_TURNS = 16
RPC_EVENTS = {"turn/completed", "process/output", "process/exited"}


@contextmanager
def child(command, *, cwd, env, stderr, stdin=subprocess.PIPE, stdout=subprocess.PIPE):
    with subprocess.Popen(
        command,
        cwd=cwd,
        env=env,
        stderr=stderr,
        stdin=stdin,
        stdout=stdout,
        start_new_session=True,
    ) as proc:
        try:
            yield proc
        finally:
            if proc.poll() is None:
                with suppress(ProcessLookupError):
                    os.killpg(proc.pid, signal.SIGKILL)
                proc.wait(timeout=5)


class Rpc:
    def __init__(self, process, record):
        self.proc, self.record, self.seq = process, record, 0
        self.incoming, self.pending = queue.Queue(), []
        self.reader = threading.Thread(target=self.read, daemon=True)
        self.reader.start()

    def read(self):
        try:
            for line in self.proc.stdout:
                self.incoming.put(json.loads(line))
        except ValueError as exc:
            self.incoming.put(exc)
        finally:
            self.incoming.put(None)

    def wait(self, predicate):
        deadline = time.monotonic() + 45
        while (remaining := deadline - time.monotonic()) > 0:
            for i, event in enumerate(self.pending):
                if predicate(event):
                    return self.pending.pop(i)
            event = self.incoming.get(timeout=remaining)
            if isinstance(event, Exception):
                raise event
            if event is None:
                raise RuntimeError("Server closed stdout")
            if predicate(event):
                return event
            if event.get("method") in RPC_EVENTS:
                self.pending.append(event)
        raise TimeoutError("Expected RPC response or event did not arrive")

    def send(self, message):
        self.proc.stdin.write((json.dumps(message) + "\n").encode())
        self.proc.stdin.flush()

    def call(self, method, params, *, started=None):
        self.seq += 1
        now = started if started is not None else time.monotonic_ns()
        self.send({"id": self.seq, "method": method, "params": params})
        reply = self.wait(lambda e: e.get("id") == self.seq)
        self.record.elapsed(method, now)
        if "error" in reply:
            raise RuntimeError(f"{method}: {reply['error']}")
        return reply["result"]

    def turn(self, thread, prompt):
        started = time.monotonic_ns()
        self.call(
            "turn/start",
            {"threadId": thread, "input": [{"type": "text", "text": prompt}]},
        )
        event = self.wait(
            lambda e: (
                e.get("method") == "turn/completed"
                and e["params"]["threadId"] == thread
            )
        )
        assert event["params"]["turn"]["status"] == "completed", event
        self.record.elapsed("turn/wall", started)

    def finish(self):
        self.proc.stdin.close()
        assert self.proc.wait(timeout=15) == 0, self.proc.returncode
        self.reader.join(timeout=2)


def tree_memory(root):
    todo, seen = [root], set()
    values = Counter(rss_kib=0, pss_kib=0, swap_kib=0, anon_kib=0, root_hwm_kib=0)
    while todo:
        pid = todo.pop()
        if pid in seen:
            continue
        seen.add(pid)
        proc = Path(f"/proc/{pid}")
        try:
            mem = {
                k: int(v) for k, v in KIB.findall((proc / "smaps_rollup").read_text())
            }
        except (FileNotFoundError, ProcessLookupError):
            if pid == root:
                raise
            continue
        values.update(
            rss_kib=mem["Rss"],
            pss_kib=mem["Pss"],
            swap_kib=mem["Swap"],
            anon_kib=mem["Anonymous"],
        )
        if pid == root:
            status = dict(KIB.findall((proc / "status").read_text()))
            values["root_hwm_kib"] = int(status["VmHWM"])
        for path in (proc / "task").glob("*/children"):
            with suppress(FileNotFoundError, ProcessLookupError):
                todo.extend(map(int, path.read_text().split()))
    return dict(values)


class Record:
    def __init__(self, measured):
        self.measured = measured
        self.samples, self.times = {}, defaultdict(list)

    def sample(self, name, proc):
        if self.measured:
            self.samples[name] = tree_memory(proc.pid)

    def elapsed(self, method, started):
        if self.measured:
            self.times[method].append((time.monotonic_ns() - started) / 1e6)


def app_workload(case, rpc, fixture, cwd, history_idle):
    def start_thread():
        return rpc.call(
            "thread/start",
            {
                "cwd": str(cwd),
                "model": "offline",
                "modelProvider": "offline",
                "approvalPolicy": "never",
                "sandbox": "danger-full-access",
            },
        )["thread"]["id"]

    def read(thread):
        return rpc.call("thread/read", {"threadId": thread, "includeTurns": True})[
            "thread"
        ]["turns"]

    def loaded():
        return rpc.call("thread/loaded/list", {})["data"]

    def sample(key):
        rpc.record.sample(key, rpc.proc)

    assert (
        rpc.call("config/read", {"cwd": str(cwd)})["config"]["model_provider"]
        == "offline"
    )
    time.sleep(0.5)
    sample("initialized")
    for _ in range(12):
        assert not loaded()
    if case == "turns":
        thread = start_thread()
        for i in range(1, 13):
            rpc.turn(thread, f"BENCH_TOOL_{i}")
            if i in (1, 3):
                sample(f"turn-{i}")
        assert fixture.calls["code"] == 12, fixture.calls
        sample("finished")
        for _ in range(5):
            assert len(read(thread)) == 12
    elif case == "children":
        start = time.monotonic_ns()
        thread = start_thread()
        rpc.turn(thread, "BENCH_SPAWN")
        live = loaded()
        assert len(live) == 3 and thread in live, live
        for other in (item for item in live if item != thread):
            until = time.monotonic() + 15
            while time.monotonic() < until:
                turns = read(other)
                if turns and turns[-1]["status"] == "completed":
                    break
                time.sleep(0.01)
            else:
                raise TimeoutError("Child thread did not complete")
        assert all(fixture.calls[f"BENCH_CHILD_{i}"] == 1 for i in (1, 2)), (
            fixture.calls
        )
        rpc.record.elapsed("children/all-complete", start)
        sample("children")
    elif case == "history":
        threads = [start_thread() for _ in range(4)]
        for j, thread in enumerate(threads):
            for i in range(HISTORY_TURNS):
                prompt = (
                    f"BENCH_LONG_{j}_{i}\n"
                    + "deterministic synthetic user history. " * 3072
                )
                rpc.turn(thread, prompt)
            assert len(read(thread)) == HISTORY_TURNS
        sample("loaded")
        time.sleep(history_idle)
        assert sorted(loaded()) == sorted(threads)
        sample("idle-loaded")
        for thread in threads:
            assert (
                rpc.call("thread/unsubscribe", {"threadId": thread})["status"]
                == "unsubscribed"
            )
        deadline = time.monotonic() + 15
        while loaded():
            if time.monotonic() > deadline:
                raise TimeoutError("History did not unload")
            time.sleep(0.05)
        time.sleep(5)  # The allocator returns freed pages in the background.
        sample("unloaded")
        resumed = rpc.call("thread/resume", {"threadId": threads[0]})["thread"]
        assert resumed["id"] == threads[0] and len(resumed["turns"]) == HISTORY_TURNS
        sample("resumed")


def executor_workload(rpc, cwd, *, idle_only):
    time.sleep(0.5)
    rpc.record.sample("idle", rpc.proc)
    if idle_only:
        return
    path = cwd / "synthetic.txt"
    path.write_bytes(b"rss-file-ok")
    result = rpc.call("fs/readFile", {"path": path.as_uri(), "sandbox": None})
    assert base64.b64decode(result["dataBase64"]) == b"rss-file-ok", result
    started = time.monotonic_ns()
    result = rpc.call(
        "process/start",
        {
            "processId": "fixture",
            "cwd": cwd.as_uri(),
            "sandbox": None,
            "argv": ["/usr/bin/printf", "rss-proc-ok"],
            "env": {},
            "tty": False,
            "pipeStdin": False,
            "arg0": None,
        },
    )
    assert result["processId"] == "fixture", result
    event = rpc.wait(
        lambda e: (
            e.get("method") == "process/exited"
            and e["params"]["processId"] == "fixture"
        )
    )
    assert event["params"]["exitCode"] == 0, event
    output = bytearray()
    expected = b"rss-proc-ok"
    while len(output) < len(expected):
        event = rpc.wait(
            lambda e: (
                e.get("method") == "process/output"
                and e["params"]["processId"] == "fixture"
            )
        )
        output.extend(base64.b64decode(event["params"]["chunk"]))
    assert output == expected, output
    rpc.record.elapsed("process/completed", started)
    rpc.record.sample("after-request", rpc.proc)


def tui_workload(command, work, env, stderr, record):
    master, slave = pty.openpty()
    try:
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("4H", 40, 120, 0, 0))
        ready, prompt, replied = threading.Event(), threading.Event(), threading.Event()

        def drain():
            output = b""
            while True:
                try:
                    buf = os.read(master, 16384)
                except OSError:
                    return  # Linux PTY master reports EIO after its slave closes.
                if not buf:
                    return
                output = (output + buf)[-32768:]
                if b"Ask SEN to do anything" in output and b" for shortcuts" in output:
                    ready.set()
                if b"BENCH_TUI" in output:
                    prompt.set()
                if b"rss-ready" in output:
                    replied.set()

        started = time.monotonic_ns()
        with child(
            command, cwd=work, env=env, stderr=stderr, stdin=slave, stdout=slave
        ) as proc:
            reader = threading.Thread(target=drain, daemon=True)
            reader.start()
            assert ready.wait(20), "TUI did not render its ready banner"
            record.elapsed("tui/ready", started)
            time.sleep(0.5)
            record.sample("idle", proc)
            os.write(master, b"\x1b[200~BENCH_TUI\x1b[201~")
            assert prompt.wait(10), "TUI did not render its prompt"
            started = time.monotonic_ns()
            os.write(master, b"\r")
            assert replied.wait(30), "TUI did not render its reply"
            record.elapsed("tui/reply", started)
            record.sample("after-reply", proc)
            os.write(master, b"\x03\x03")
            with suppress(subprocess.TimeoutExpired):
                proc.wait(timeout=3)
    finally:
        os.close(slave)
        os.close(master)


def config(home, work, port, case):
    cfg = {
        "system1.enabled": False,
        "model": "offline",
        "model_provider": "offline",
        "model_context_window": 1048576,
        "model_auto_compact_token_limit": 1000000,
        "model_providers.offline.name": "RSS harness",
        "model_providers.offline.wire_api": "responses",
        "model_providers.offline.request_max_retries": 0,
        "model_providers.offline.stream_max_retries": 0,
        "model_providers.offline.supports_websockets": False,
        "model_providers.offline.base_url": f"http://127.0.0.1:{port}/v1",
        "chatgpt_base_url": f"http://127.0.0.1:{port}",
        "web_search": "disabled",
        "project_root_markers": [],
        "features.apps": False,
        "features.plugins": False,
        "features.shell_snapshot": False,
        "features.shell_snapshot_v2": False,
        "features.code_mode": case == "turns",
        "features.code_mode_only": case == "turns",
        "check_for_update_on_startup": False,
        "diagnostic_log_capture": False,
        "analytics.enabled": False,
        "thread_unload_delay_secs": 1 if case == "history" else 120,
        "approval_policy": "never",
    }
    if case == "tui-idle":
        cfg[f"projects.{json.dumps(str(work))}.trust_level"] = "trusted"
    if case == "children":
        cfg.update(
            {
                "features.multi_agent_v2.max_concurrent_threads_per_session": 3,
                "features.multi_agent_v2.tool_namespace": "agents",
                "features.multi_agent_v2.expose_spawn_agent_model_overrides": False,
            }
        )
    (home / "config.toml").write_text(
        "\n".join(f"{k} = {json.dumps(v)}" for k, v in cfg.items()) + "\n"
    )


def workload(
    package,
    case,
    *,
    history_idle,
    measured=False,
    prefix=(),
    executor_idle_only=False,
):
    record = Record(measured)
    before = os.getloadavg()
    with (
        TemporaryDirectory(prefix=".sen-footprint-", dir=Path.home()) as location,
        responses() as fixture,
    ):
        root = Path(location)
        home, work, tmp = (root / name for name in ("home", "work", "tmp"))
        for path in (home, work, tmp):
            path.mkdir()
        env = {
            "HOME": str(home),
            "CODEX_HOME": str(home),
            "TMPDIR": str(tmp),
            "PATH": f"{package / 'codex-path'}:{os.defpath}",
            "LANG": "C.UTF-8",
            "TERM": "xterm-256color",
            "http_proxy": "http://127.0.0.1:1",
            "https_proxy": "http://127.0.0.1:1",
            "ALL_PROXY": "http://127.0.0.1:1",
            "no_proxy": "127.0.0.1,localhost",
        }
        config(home, work, fixture.server_port, case)
        cli = [*prefix, str(package / "bin/codex"), "--no-daemon"]
        app_server = package / "bin/codex-app-server"
        executor = [*prefix, str(package / "bin/codex-exec-server")]
        errpath = root / "stderr.txt"
        with errpath.open("wb") as stderr:
            try:
                if case == "tui-idle":
                    tui_workload(cli, work, env, stderr, record)
                elif case == "exec":
                    cmd = [*cli, "exec", "--skip-git-repo-check", "BENCH_EXEC"]
                    for held in (False, True) if measured else (False,):
                        if held:
                            fixture.entered.clear()
                            fixture.release.clear()
                        start = time.monotonic_ns()
                        with child(
                            cmd,
                            cwd=work,
                            env=env,
                            stderr=stderr,
                            stdin=subprocess.DEVNULL,
                        ) as proc:
                            if held:
                                assert fixture.entered.wait(30), "No exec request"
                                record.sample("awaiting-model", proc)
                                fixture.release.set()
                            out, _ = proc.communicate(timeout=45)
                            assert proc.returncode == 0 and b"rss-ready" in out, (
                                proc.returncode,
                                out,
                            )
                        if not held:
                            record.elapsed("exec/wall", start)
                else:
                    standalone = case == "exec-server"
                    if standalone:
                        cmd = executor
                    elif app_server.is_file():
                        cmd = [*prefix, str(app_server)]
                    else:
                        cmd = [*cli, "app-server"]
                    started = time.monotonic_ns()
                    with child(
                        [*cmd, "--listen", "stdio://"], cwd=work, env=env, stderr=stderr
                    ) as proc:
                        rpc = Rpc(proc, record)
                        params = (
                            {"clientName": "rss-bench"}
                            if standalone
                            else {
                                "clientInfo": {"name": "rss-bench", "version": "1"},
                                "capabilities": {"experimentalApi": True},
                            }
                        )
                        init = rpc.call("initialize", params, started=started)
                        rpc.send(
                            {"method": "initialized", "params": {}}
                            if standalone
                            else {"method": "initialized"}
                        )
                        if standalone:
                            assert (
                                init["sessionId"]
                                and rpc.call("environment/info", {})
                                == init["environmentInfo"]
                            )
                            executor_workload(rpc, work, idle_only=executor_idle_only)
                        else:
                            app_workload(case, rpc, fixture, work, history_idle)
                        rpc.finish()
            except Exception as exc:
                raise RuntimeError(
                    f"{case} failed; provider={fixture.calls} errors={fixture.errors}:\n"
                    f"{errpath.read_text(errors='replace')[-6000:]}"
                ) from exc
    return {
        "case": case,
        "samples": record.samples,
        "latency_ms": dict(record.times),
        "load_before": before,
        "load_after": os.getloadavg(),
        "provider_requests": fixture.calls["requests"],
    }


def stage(source, dest, binaries):
    if not (source / "codex-package.json").is_file() or not all(
        (source / "bin" / name).is_file() for name in binaries
    ):
        raise ValueError(f"Not a standalone SEN package: {source}")
    # Do not follow a link out of the given package, or advise an installed inode.
    shutil.copytree(source, dest, symlinks=True)
    files = []
    for path in sorted(dest.rglob("*")):
        if path.is_symlink():
            raise ValueError(f"Package contains a symlink: {path.relative_to(dest)}")
        if path.is_file():
            files.append(path)
    identities = {}
    for name in binaries:
        path = dest / "bin" / name
        with path.open("rb") as file:
            identities[name] = {
                "bytes": path.stat().st_size,
                "sha256": hashlib.file_digest(file, "sha256").hexdigest(),
            }
    # Hash before eviction. Fresh writable cache folios inflate mapped RSS.
    for path in files:
        if path.stat().st_nlink != 1:
            raise ValueError(f"Not a private staging file: {path}")
        with path.open("rb") as file:
            os.fsync(file.fileno())
            os.posix_fadvise(file.fileno(), 0, 0, os.POSIX_FADV_DONTNEED)
    return {"binaries": identities, "evicted_files": len(files)}


def summarize(runs, cases):
    table = {case: {} for case in cases}
    for case in cases:
        for arm in ("A", "B"):
            group = [r for r in runs if r["case"] == case and r["arm"] == arm]
            latency = defaultdict(list)
            for run in group:
                for metric, series in run["latency_ms"].items():
                    latency[metric].extend(series)
            idle = [r["samples"][IDLE[case]] for r in group]
            peaks = [
                max(max(s["rss_kib"], s["root_hwm_kib"]) for s in r["samples"].values())
                for r in group
            ]
            table[case][arm] = {
                "idle_rss_kib": statistics.median(s["rss_kib"] for s in idle),
                "idle_swap_kib": statistics.median(s["swap_kib"] for s in idle),
                "high_rss_kib": statistics.median(peaks),
                "latency_ms": {
                    k: {
                        "p50": statistics.median(v),
                        "p95": sorted(v)[(95 * len(v) - 1) // 100],
                        "n": len(v),
                    }
                    for k, v in latency.items()
                },
            }
    return table


def print_summary(table):
    print(
        f"{'Scenario':<14} {'Idle RSS KiB A→B':>23} {'High RSS KiB A→B':>23} {'Idle swap KiB A→B':>20}"
    )
    for case, arms in table.items():
        a, b = arms["A"], arms["B"]
        cols = [
            f"{a[k]:,.0f} → {b[k]:,.0f}"
            for k in ("idle_rss_kib", "high_rss_kib", "idle_swap_kib")
        ]
        print(f"{case:<14} {cols[0]:>23} {cols[1]:>23} {cols[2]:>20}")
    print(f"\n{'Scenario / latency metric':<40} {'p50 ms A→B':>22} {'p95 ms A→B':>22}")
    for case, arms in table.items():
        a, b = (arms[key]["latency_ms"] for key in ("A", "B"))
        for metric in a:
            key = f"{case} / {metric}"
            cols = [f"{a[metric][q]:.3f} → {b[metric][q]:.3f}" for q in ("p50", "p95")]
            print(f"{key:<40} {cols[0]:>22} {cols[1]:>22}")


def main():
    if not __debug__:
        raise SystemExit("Run without -O so the fixture checks are enabled")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--baseline", required=True, type=Path)
    parser.add_argument("--candidate", required=True, type=Path)
    parser.add_argument("--output", required=True, type=Path, help="New JSON report")
    parser.add_argument("--scenarios", nargs="+", choices=tuple(IDLE))
    parser.add_argument("--runs", type=int, default=5, help="Pairs per scenario")
    parser.add_argument(
        "--history-idle", type=float, default=60, help="Seconds before history unload"
    )
    args = parser.parse_args()
    server = (args.baseline / "bin/codex-app-server").is_file()
    if server != (args.candidate / "bin/codex-app-server").is_file():
        parser.error("Compare packages of the same kind")
    binaries = ("codex-app-server", *BINARIES[1:]) if server else BINARIES
    if not args.scenarios:
        args.scenarios = SERVER_CASES if server else list(IDLE)
    if server and not set(args.scenarios).issubset(SERVER_CASES):
        parser.error("Standalone app-server supports only " + ", ".join(SERVER_CASES))
    if (
        args.runs < 1
        or args.history_idle < 0
        or len(set(args.scenarios)) != len(args.scenarios)
    ):
        parser.error(
            "Require positive pair count, nonnegative history idle and unique scenarios"
        )
    if args.output.exists():
        parser.error(f"Refusing to overwrite {args.output}")
    sources = {"A": args.baseline.resolve(), "B": args.candidate.resolve()}
    runs = []
    with TemporaryDirectory(
        prefix=".sen-footprint-package-", dir=Path.home()
    ) as location:
        staged = {arm: Path(location) / arm for arm in sources}
        identities = {
            arm: stage(src, staged[arm], binaries) for arm, src in sources.items()
        }
        for number in range(args.runs):
            for i, case in enumerate(args.scenarios):
                order = ("A", "B") if (number + i) % 2 == 0 else ("B", "A")
                if number == 0:
                    for arm in reversed(order):
                        workload(
                            staged[arm], case, history_idle=min(args.history_idle, 2)
                        )
                for arm in order:
                    print(f"{case} {number + 1}/{args.runs} {arm}", flush=True)
                    run = workload(
                        staged[arm], case, history_idle=args.history_idle, measured=True
                    )
                    runs.append(dict(run, pair=number + 1, arm=arm))
    summary = summarize(runs, args.scenarios)
    result = {
        "platform": platform.platform(),
        "affinity": sorted(os.sched_getaffinity(0)),
        "history_idle_seconds": args.history_idle,
        "packages": {k: str(v) for k, v in sources.items()},
        "staging": {
            "method": "private copy + fsync + POSIX_FADV_DONTNEED (dd nocache)",
            "warmups_per_arm_per_scenario": 1,
            "arms": identities,
        },
        "runs": runs,
        "summary": summary,
    }
    with args.output.open("x") as output:
        json.dump(result, output, indent=2)
        output.write("\n")
    print_summary(summary)


if __name__ == "__main__":
    main()
