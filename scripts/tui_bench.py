#!/usr/bin/env python3
"""Run repeatable Linux PTY benchmarks against a SEN CLI and its companion host.

Each case gets an isolated home and synthetic rollouts. No user login or model
server is needed. RSS and CPU are for the interactive CLI PID, not its children.
Latency samples, benchmark metadata and terminal diagnostics are written to disk.
"""

import argparse
import errno
import fcntl
import hashlib
import json
import math
import os
import pty
import re
import select
import signal
import statistics
import struct
import sys
import tempfile
import termios
import time
from collections import deque
from contextlib import suppress
from pathlib import Path

from tui_bench_fixture import MAIN_MARKER, SIDE_MARKERS, mixed_output, prepare_case

WORKLOADS = (
    "startup",
    "hydrate",
    "typing",
    "scroll",
    "switch",
    "switch_work",
    "concurrency",
    "memory",
    "resize",
    "lifecycle",
)
RSS_FIELDS = ("Rss", "Pss", "Anonymous", "File_Rss", "Private_Dirty", "Threads")
FRAME_END = b"\x1b[?2026l"
ANSI = re.compile(rb"\x1b\[[0-?]*[ -/]*[@-~]|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)")
CURSOR = re.compile(rb"\x1b\[(\d+);(\d+)H\x1b\[\?25h" + re.escape(FRAME_END) + rb"$")
POSITION_OR_QUERY = re.compile(rb"\x1b\[(?:(\d+);(\d+)H|(6n)|(c))")
SWITCH = b"\x1f"  # Legacy terminal encoding of Ctrl+/.
F4, F6, F7, F8 = b"\x1bOS", b"\x1b[17~", b"\x1b[18~", b"\x1b[19~"
HOME, DOWN, ENTER, ESCAPE = b"\x1b[H", b"\x1b[B", b"\r", b"\x1b"
HISTORY_FIRST, HISTORY_LAST = b"\x1b[1;5H", b"\x1b[1;5F"
SCHEMA_VERSION = 2


def screen_text(data):
    return ANSI.sub(b"", data)


def ms(start, end):
    return (end - start) * 1000


class Terminal:
    """Drain synchronized-update frames and retain the terminal traffic on failure."""

    def __init__(self, binary, case, thread_id, size, transcript):
        home = case / "codex"
        workspace = case / "work"
        # Do not inherit auth, config, daemon, or terminal-emulator variables.
        env = {
            key: os.environ[key]
            for key in ("PATH", "LANG", "LC_ALL", "USER")
            if key in os.environ
        }
        env.update(
            HOME=str(case),
            XDG_CONFIG_HOME=str(case / "config"),
            XDG_STATE_HOME=str(case / "state"),
            XDG_CACHE_HOME=str(case / "cache"),
            CODEX_HOME=str(home),
            OPENAI_API_KEY="sk-tui-bench-local-only",
            OPENAI_BASE_URL="http://127.0.0.1:1/v1",
            TERM="xterm-256color",
            SHELL="/bin/bash",
        )
        self.transcript = transcript.open("wb")
        self.cols, self.rows = size
        self.pending = bytearray()
        self.frames = deque()
        self.query_tail = b""
        self.cursor = (1, 1)
        self.bytes_read = 0
        self.status = None
        self.started = time.perf_counter()
        self.pid, self.fd = pty.fork()
        if self.pid == 0:
            try:
                self._set_size(0, *size)
                os.chdir(workspace)
                argv = [str(binary), "--no-daemon"]
                if thread_id:
                    argv += ["resume", thread_id]
                os.execve(binary, argv, env)
            except OSError as error:
                os.write(2, f"cannot launch benchmark CLI: {error}\n".encode())
                os._exit(127)

    @staticmethod
    def _set_size(fd, cols, rows):
        fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, 0, 0))

    def check_alive(self):
        if self.status is None:
            pid, status = os.waitpid(self.pid, os.WNOHANG)
            if pid:
                self.status = os.waitstatus_to_exitcode(status)
        if self.status is not None:
            raise RuntimeError(
                f"TUI exited unexpectedly (exit code {self.status}); see {self.transcript.name}"
            )

    def close(self):
        try:
            self.check_alive()
            expected_exits = set()
            pid = 0
            # pty.fork gives the child its own session/process group.
            for sig in (signal.SIGHUP, signal.SIGKILL):
                try:
                    os.killpg(self.pid, sig)
                except ProcessLookupError:
                    break
                expected_exits.add(-sig)
                for _ in range(20):
                    pid, status = os.waitpid(self.pid, os.WNOHANG)
                    if pid:
                        break
                    time.sleep(0.01)
                if pid:
                    break
            if not pid:
                _, status = os.waitpid(self.pid, 0)
            self.status = os.waitstatus_to_exitcode(status)
            # The process can exit between the liveness check and the signal.
            if self.status not in expected_exits:
                self.check_alive()
        finally:
            os.close(self.fd)
            self.transcript.close()

    def read_frame(self, deadline):
        if self.frames:
            return self.frames.popleft()
        self.check_alive()
        if not select.select([self.fd], [], [], max(0, deadline - time.perf_counter()))[
            0
        ]:
            return None
        try:
            data = os.read(self.fd, 65536)
        except OSError as error:
            if error.errno != errno.EIO:
                raise
            data = b""
        arrival = time.perf_counter()
        if not data:
            self.check_alive()
            raise RuntimeError(f"TUI closed its PTY; see {self.transcript.name}")
        self.transcript.write(data)
        self.bytes_read += len(data)
        # A PTY is not a terminal emulator. Without a CPR reply the CLI waits for
        # a two-second timeout on every resize. Answer standard position and DA
        # queries; advertise only legacy keyboard input, which the keys below use.
        controls = self.query_tail + data
        for control in POSITION_OR_QUERY.finditer(controls):
            if control.end() <= len(self.query_tail):
                continue
            row, col, position_query, attributes_query = control.groups()
            if position_query:
                os.write(self.fd, b"\x1b[%d;%dR" % self.cursor)
            elif attributes_query:
                os.write(self.fd, b"\x1b[?1;2c")
            else:
                self.cursor = (int(row), int(col))
        self.query_tail = controls[-24:]
        self.pending.extend(data)
        while (position := self.pending.find(FRAME_END)) != -1:
            end = position + len(FRAME_END)
            self.frames.append((arrival, bytes(self.pending[:end])))
            del self.pending[:end]
        return self.frames.popleft() if self.frames else None

    def drain(self, seconds):
        deadline = time.perf_counter() + seconds
        frames = []
        while time.perf_counter() < deadline:
            if (frame := self.read_frame(deadline)) is not None:
                frames.append(frame)
        return frames

    def paint(self, label, predicate, *, start, follow=False, timeout=30):
        """Stop the clock at the first expected frame, not at a quiet-period heuristic."""
        deadline = start + timeout
        frames = total_bytes = 0
        tail = b""
        while time.perf_counter() < deadline:
            if (next_frame := self.read_frame(deadline)) is None:
                continue
            arrival, frame = next_frame
            if arrival < start:
                continue
            body = screen_text(frame)
            tail = (tail + body)[-350:]
            frames += 1
            total_bytes += len(frame)
            if predicate(frame, body):
                sample = {
                    "latency_ms": ms(start, arrival),
                    "pty_bytes": total_bytes,
                    "frames": frames,
                }
                # Give async reflow its normal opportunity to finish, off the clock.
                if follow:
                    self.drain(0.4)
                return sample
        raise RuntimeError(
            f"no expected frame for {label}; see {self.transcript.name}; tail: {tail!r}"
        )

    def send(self, keys, label, predicate, *, follow=False, timeout=30):
        start = time.perf_counter()
        os.write(self.fd, keys)
        return self.paint(label, predicate, start=start, follow=follow, timeout=timeout)

    def focus(self, frame, side=False):
        match = CURSOR.search(frame)
        if not match:
            return False
        row, col = map(int, match.groups())
        return row == self.rows - 3 and (col > self.cols // 2) == side

    def cpu(self):
        # comm can contain spaces and parentheses; the fields after it start at #3.
        fields = Path(f"/proc/{self.pid}/stat").read_text().rsplit(")", 1)[1].split()
        return (int(fields[11]) + int(fields[12])) / os.sysconf("SC_CLK_TCK")

    def memory(self):
        self.check_alive()
        proc = Path(f"/proc/{self.pid}")
        values = {}
        for name in ("smaps_rollup", "status"):
            values.update(
                {
                    key: int(value)
                    for key, value in re.findall(
                        r"^(\w+):\s+(\d+)(?: kB)?$",
                        (proc / name).read_text(),
                        re.MULTILINE,
                    )
                }
            )
        # smaps_rollup does not expose a File_Rss field on normal Linux kernels.
        # Use status's file-only RssFile, not Rss - Anonymous (which includes shmem).
        values["File_Rss"] = values["RssFile"]
        return {key: values[key] for key in RSS_FIELDS} | {"Peak_Rss": values["VmHWM"]}

    def settled(self):
        before = self.cpu()
        start = time.perf_counter()
        self.drain(2)
        return {
            **self.memory(),
            "idle_cpu_pct": 100 * (self.cpu() - before) / (time.perf_counter() - start),
        }


def load_retained_history(terminal, marker):
    # Resume renders only the recent page. Reach the earliest owned turn before
    # taking a retained-memory or warm-switch sample, then return to the bottom.
    first = re.compile(marker + rb"(?:finished)?round0[.:]")
    for _ in range(12):
        os.write(terminal.fd, HISTORY_FIRST)
        if any(
            first.search(screen_text(frame).replace(b" ", b""))
            for _, frame in terminal.drain(1)
        ):
            break
    else:
        raise RuntimeError(
            f"did not reach first turn of {marker!r}; see {terminal.transcript.name}"
        )
    terminal.send(
        HISTORY_LAST,
        "return to latest turn",
        lambda _, body, marker=marker: marker in body,
        follow=True,
    )


def activate_sides(terminal, sides, *, load_history=False, reopen=False):
    samples = []
    for index, marker in enumerate(SIDE_MARKERS[:sides]):
        if index:
            terminal.send(
                SWITCH,
                "return to Main",
                lambda f, _: terminal.focus(f, side=False),
                follow=True,
            )
        terminal.send(
            F8,
            "saved side-chat chooser",
            lambda _, body: SIDE_MARKERS[sides - 1] in body,
            follow=True,
        )
        if not index and reopen:
            # Saved chats remain in the chooser, which remembers the previous selection.
            os.write(terminal.fd, HOME)
            terminal.drain(0.1)
        if index or reopen:
            # From the New row or the previously opened chat, select the next saved chat.
            terminal.send(
                DOWN,
                "select next saved side chat",
                lambda _, body, marker=marker: marker in body,
            )
        sample = terminal.send(
            ENTER,
            f"hydrate {marker.decode()}",
            lambda frame, body, marker=marker: (
                terminal.focus(frame, side=True)
                and marker + b"finishedround" in body.replace(b" ", b"")
            ),
            follow=True,
        )
        if load_history:
            load_retained_history(terminal, marker)
        samples.append(sample | {"memory": terminal.memory()})
    return samples


def typing(terminal, expanded):
    details = {}
    if expanded:
        terminal.send(F4, "focus Worked activity", lambda _, body: b"Worked" in body)
        terminal.send(
            ENTER, "open Worked group", lambda _, body: b"Ran 50" in body, follow=True
        )
        terminal.send(DOWN, "focus command group", lambda _, body: b"Ran 50" in body)
        details["open_ms"] = terminal.send(
            ENTER,
            "expand command group",
            lambda _, body: b"sample-0-" in body,
            follow=True,
        )["latency_ms"]
        terminal.send(
            ESCAPE,
            "return to composer",
            lambda f, _: terminal.focus(f, side=False),
        )
        terminal.drain(0.35)
    cpu = terminal.cpu()
    start = time.perf_counter()
    samples = []
    for index in range(-3, 30):
        key = bytes([65 + (index + 3) % 26])
        sent = time.perf_counter()
        before_bytes = terminal.bytes_read
        sample = terminal.send(
            key,
            f"echo {key!r}",
            lambda frame, body: (
                body.strip().startswith(key)
                and frame.endswith(
                    b"\x1b[%d;%dH\x1b[?25h" % (terminal.rows - 3, 7 + index) + FRAME_END
                )
            ),
            timeout=3,
        )
        rest = terminal.drain(max(0, sent + 0.22 - time.perf_counter()))
        if index >= 0:
            sample.update(
                key=key.decode(),
                pty_bytes=terminal.bytes_read - before_bytes,
                frames=sample["frames"] + len(rest),
            )
            samples.append(sample)
        else:
            cpu = terminal.cpu()
            start = time.perf_counter()
    return details | {
        "samples": samples,
        "cpu_s": terminal.cpu() - cpu,
        "elapsed_s": time.perf_counter() - start,
    }


def switch(terminal, sides):
    start_rss = terminal.memory()
    # Start on the last attached side chat. Warm both Ctrl+/ directions twice.
    for side in (False, True, False, True):
        terminal.send(
            SWITCH,
            "warm Ctrl+/",
            lambda f, _, side=side: terminal.focus(f, side=side),
            follow=True,
        )
    ctrl_count = 24
    tab_count = 12 if sides > 1 else 0
    samples = []
    for keys, side, marker, direction in [
        (SWITCH, i % 2 == 1, None, "to_side" if i % 2 else "to_main")
        for i in range(ctrl_count)
    ] + [
        (F7, True, SIDE_MARKERS[i % sides], "next_side_tab") for i in range(tab_count)
    ]:
        cpu = terminal.cpu()
        sample = terminal.send(
            keys,
            direction,
            lambda f, _, side=side, marker=marker: (
                terminal.focus(f, side=side)
                and (marker is None or b"\x1b[7m\x1b[1m " + marker in f)
            ),
            follow=True,
        )
        samples.append(
            sample | {"direction": direction, "cpu_ms": ms(cpu, terminal.cpu())}
        )
    return {"samples": samples, "rss_before": start_rss}


def submit_shell(terminal, command):
    # Paste as one editor event; neither the command nor its marker is a series
    # of simulated keypresses.
    os.write(terminal.fd, b"\x1b[200~!" + command.encode() + b"\x1b[201~")
    terminal.drain(0.25)
    start = time.perf_counter()
    os.write(terminal.fd, ENTER)
    return start


def verify_shell_output(terminal, case, expected):
    missing = dict(expected)
    source = re.compile(rb'"source"\s*:\s*"user_shell"')
    for path in (case / "codex" / "sessions").rglob("*.jsonl"):
        thread_id = path.stem[-36:]
        if thread_id not in missing:
            continue
        with path.open("rb") as rollout:
            for line in rollout:
                if not source.search(line):
                    continue
                item = json.loads(line).get("payload", {}).get("item", {})
                if (
                    item.get("type") == "CommandExecution"
                    and item.get("exit_code") == 0
                    and item.get("aggregated_output") == missing[thread_id]
                ):
                    del missing[thread_id]
                    break
    if missing:
        raise RuntimeError(
            f"missing successful exact shell output for {', '.join(missing)}; "
            f"see {terminal.transcript.name}"
        )


def execute_switch_work(terminal, case, threads, output_bytes):
    expected = {}
    # Visit every side in tab order and finish local work on Main.
    for pane in (*range(1, len(threads)), 0):
        if len(threads) > 2 and pane:
            marker = SIDE_MARKERS[pane - 1]
            terminal.send(
                F7,
                f"focus side {pane} before shell work",
                lambda frame, _, marker=marker: (
                    terminal.focus(frame, side=True)
                    and b"\x1b[7m\x1b[1m " + marker in frame
                ),
                follow=True,
            )
        elif not pane:
            terminal.send(
                SWITCH,
                "focus Main before shell work",
                lambda frame, _: terminal.focus(frame, side=False),
                follow=True,
            )
        done = f"BENCH-WORK-{pane}-DONE"
        suffix = f"\n{done}\n"
        output = mixed_output(f"work:{pane}", output_bytes - len(suffix)) + suffix
        assert len(output.encode("ascii")) == output_bytes
        name = f"local-output-{pane}.txt"
        (case / "work" / name).write_text(output, encoding="ascii")
        start = submit_shell(terminal, f"cat {name}")
        terminal.paint(
            f"settle local shell work in pane {pane}",
            lambda frame, body, done=done, pane=pane: (
                done.encode() in body and terminal.focus(frame, side=bool(pane))
            ),
            start=start,
            follow=True,
        )
        expected[threads[pane]] = output
    terminal.drain(2)
    verify_shell_output(terminal, case, expected)
    terminal.send(
        SWITCH,
        "focus last side after shell work",
        lambda frame, _: terminal.focus(frame, side=True),
        follow=True,
    )
    return sum(len(output) for output in expected.values())


def resize(terminal, sides):
    samples = []
    # The first transition changes width only: do not accidentally fix that case
    # by sending a different height or a keyboard shortcut to trigger the redraw.
    targets = [(115, 28), (172, 46), (120, 34), (172, 46)]
    if sides:
        terminal.send(
            SWITCH,
            "focus Main before resizing",
            lambda f, _: terminal.focus(f, side=False),
            follow=True,
        )
        targets.insert(0, (90, 28))
    previous = "172x46" if sides else "90x28"
    for cols, rows in targets:
        terminal.cols, terminal.rows = cols, rows
        start = time.perf_counter()
        terminal._set_size(terminal.fd, cols, rows)
        sample = terminal.paint(
            f"resize to {cols}x{rows}",
            lambda frame, body: (
                terminal.focus(frame, side=False) and MAIN_MARKER in body
            ),
            start=start,
            follow=True,
        )
        current = f"{cols}x{rows}"
        if current in ("115x28", "120x34") or previous == "120x34":
            samples.append(sample | {"geometry": f"{previous} to {current}"})
        previous = current
    terminal.check_alive()
    terminal.send(
        b"Z",
        "verify composer after resize",
        lambda _, body: body.strip().startswith(b"Z"),
        timeout=3,
    )
    return {"samples": samples}


def concurrency(terminal, case, threads):
    samples = []
    rss_before = terminal.memory()
    # Use only synthetic local commands. A file barrier proves overlap rather
    # than assuming both jobs started because Enter was pressed in each pane.
    for pane, other in [("S", "M"), ("M", "S")]:
        command = (
            f"touch bench-start-{pane}; for i in $(seq 1 200); do "
            f"test ! -e bench-start-{other} || break; sleep 0.05; done; "
            f"test -e bench-start-{other} || exit 1; "
            f"for n in $(seq 1 200); do printf '{pane}_%03d\\n' \"$n\"; "
            "if [ $((n % 10)) -eq 0 ]; then sleep 0.4; fi; done; "
            f"printf 'BENCH-LIVE-%s-DONE\\n' {pane}; touch bench-end-{pane}"
        )
        submit_shell(terminal, command)
        if pane == "S":
            terminal.drain(0.3)
            terminal.send(
                SWITCH,
                "focus Main during live command",
                lambda f, _: terminal.focus(f, side=False),
            )
    end = time.perf_counter() + 8
    while not all(
        (case / "work" / f"bench-start-{pane}").exists() for pane in ("M", "S")
    ):
        if time.perf_counter() >= end:
            raise RuntimeError(
                f"both local ! commands did not start; see {terminal.transcript.name}"
            )
        terminal.drain(0.05)
    rss_live = terminal.memory()
    for side in (True, False, True, False):
        cpu = terminal.cpu()
        # Later stream paints are not part of input-to-focus latency.
        result = terminal.send(
            SWITCH, "live Ctrl+/", lambda f, _, side=side: terminal.focus(f, side=side)
        )
        switch_cpu_ms = ms(cpu, terminal.cpu())
        key = b"Z"
        typing_result = terminal.send(
            key,
            "live echo",
            lambda frame, body, side=side: (
                b"Z" in body and terminal.focus(frame, side=side)
            ),
            timeout=3,
        )
        os.write(terminal.fd, b"\x7f")
        terminal.drain(0.1)
        samples.append(
            result
            | {
                "direction": "to_side" if side else "to_main",
                "key_echo_ms": typing_result["latency_ms"],
                "cpu_ms": switch_cpu_ms,
            }
        )
        if any((case / "work" / f"bench-end-{pane}").exists() for pane in ("M", "S")):
            raise RuntimeError(
                f"commands completed before all live samples; see {terminal.transcript.name}"
            )
    # Ratatui may paint only the changed suffix of the last numeric line. A new
    # sentinel line proves the tail reached each pane without parsing the screen.
    pending = {b"BENCH-LIVE-M-DONE", b"BENCH-LIVE-S-DONE"}
    deadline = time.perf_counter() + 15
    while pending and time.perf_counter() < deadline:
        next_frame = terminal.read_frame(deadline)
        if next_frame is not None:
            body = screen_text(next_frame[1])
            pending -= {token for token in pending if token in body}
    if pending:
        raise RuntimeError(
            f"missing screen output {pending}; see {terminal.transcript.name}"
        )
    terminal.drain(0.4)
    expected = {
        thread: "".join(f"{pane}_{i:03d}\n" for i in range(1, 201))
        + f"BENCH-LIVE-{pane}-DONE\n"
        for pane, thread in zip(("M", "S"), (threads[0], threads[-1]))
    }
    verify_shell_output(terminal, case, expected)
    return {
        "samples": samples,
        "rss_before": rss_before,
        "rss_live": rss_live,
        "verified_output_lines": 400,
    }


def lifecycle(terminal, sides):
    cycles = []
    for cycle in range(3):
        activate_sides(terminal, sides, load_history=True, reopen=cycle > 0)
        terminal.send(
            SWITCH,
            "visit Main",
            lambda frame, _: terminal.focus(frame, side=False),
            follow=True,
        )
        before = terminal.settled()
        terminal.send(
            SWITCH,
            "focus open side",
            lambda frame, _: terminal.focus(frame, side=True),
            follow=True,
        )
        for remaining in range(sides - 1, -1, -1):
            # CloseTab selects the most recently visited remaining side, or Main.
            terminal.send(
                F6,
                "close active side tab",
                lambda frame, body, remaining=remaining: (
                    terminal.focus(frame, side=bool(remaining))
                    and (not remaining or SIDE_MARKERS[remaining - 1] in body)
                ),
                follow=True,
            )
            if remaining:
                # A legacy terminal has no key-release event. Let the F6
                # view-transition guard expire before pressing F6 again.
                terminal.drain(1)
        after = terminal.settled()
        os.write(terminal.fd, SWITCH)
        if any(terminal.focus(frame, side=True) for _, frame in terminal.drain(0.5)):
            raise RuntimeError(f"side tabs remain open; see {terminal.transcript.name}")
        cycles.append({"before_close": before, "after_close": after})
    return {"samples": [], "cycles": cycles}


def scenarios(workloads, sides, sizes):
    for workload in workloads:
        if workload == "startup":
            yield workload, "cold", 0, 0
            continue
        for side_count in sides:
            if (
                workload in ("switch", "switch_work", "concurrency", "lifecycle")
                and not side_count
            ):
                continue
            if workload in ("switch", "switch_work", "memory"):
                for size in sizes:
                    yield workload, f"s{side_count}-{size}B", side_count, size
            elif workload == "typing":
                if side_count == 0:
                    for mode in ("folded", "expanded"):
                        yield workload, f"s0-{mode}", 0, 16384
            else:
                yield workload, f"s{side_count}", side_count, 16384


def run_case(binary, workload, scenario, sides, output_bytes, evidence):
    evidence.mkdir()
    with tempfile.TemporaryDirectory(prefix="sen-tui-bench-") as temp:
        case = Path(temp)
        threads = prepare_case(case, workload, sides, output_bytes)
        size = (
            (90, 28)
            if workload == "resize" and not sides
            else (144, 42)
            if workload == "typing" and not sides
            else (172, 46)
        )
        terminal = Terminal(
            binary,
            case,
            threads[0] if threads else None,
            size,
            evidence / "terminal.pty",
        )
        try:
            initial = terminal.paint(
                "initial interactive frame",
                (
                    lambda f, body: (
                        terminal.focus(f, side=False)
                        and b"Ask SEN" in body
                        and b"loading" not in body
                    )
                )
                if workload == "startup"
                else (
                    lambda f, body: (
                        MAIN_MARKER in body and terminal.focus(f, side=False)
                    )
                ),
                start=terminal.started,
                follow=workload != "startup",
            )
            if workload == "startup":
                terminal.send(
                    b"Z",
                    "verify startup is interactive",
                    lambda _, body: body.strip() == b"Z",
                    timeout=3,
                )
            terminal.drain(0.5)
            load_history = workload in (
                "memory",
                "switch",
                "switch_work",
                "scroll",
                "lifecycle",
            )
            if load_history:
                load_retained_history(terminal, MAIN_MARKER)
            main_rss = terminal.settled() if workload == "memory" else terminal.memory()
            opened = (
                []
                if workload == "lifecycle"
                else activate_sides(terminal, sides, load_history=load_history)
            )
            details = {"samples": [initial]}
            if workload == "hydrate":
                details["samples"] = [initial | {"direction": "main"}] + [
                    sample | {"direction": f"side{i}"}
                    for i, sample in enumerate(opened, 1)
                ]
            elif workload == "typing":
                details = typing(terminal, scenario == "s0-expanded")
            elif workload in ("switch", "switch_work"):
                after_work = workload == "switch_work"
                shell_bytes = (
                    execute_switch_work(terminal, case, threads, output_bytes)
                    if after_work
                    else 0
                )
                details = switch(terminal, sides)
                if after_work:
                    details["verified_shell_output_bytes"] = shell_bytes
            elif workload == "scroll":
                details = scroll(terminal, sides)
            elif workload == "resize":
                details = resize(terminal, sides)
            elif workload == "concurrency":
                details = concurrency(terminal, case, threads)
            elif workload == "memory":
                details = {"samples": []}
            elif workload == "lifecycle":
                details = lifecycle(terminal, sides)
            settled = terminal.settled()
            terminal.check_alive()
            result = details | {
                "memory": settled,
                "process_cpu_s": terminal.cpu(),
                "rss_main_only": main_rss,
                "initial": initial,
                "side_hydration": opened,
            }
        except BaseException:
            with suppress(OSError, RuntimeError):
                terminal.close()
            raise
        else:
            terminal.close()
    return result


def scroll(terminal, sides):
    if sides:
        terminal.send(
            SWITCH,
            "focus Main before scrolling",
            lambda frame, _: terminal.focus(frame),
            follow=True,
        )
    samples = []
    for key, direction in ((b"\x1b[5~", "earlier"), (b"\x1b[6~", "later")):
        for _ in range(10):
            samples.append(
                terminal.send(
                    key,
                    f"scroll {direction}",
                    lambda frame, body: terminal.focus(frame) and MAIN_MARKER in body,
                )
                | {"direction": direction}
            )
    return {"samples": samples}


def describe_binary(path):
    if not os.access(path, os.X_OK):
        raise ValueError(f"not an executable: {path}")
    with path.open("rb") as binary:
        return {
            "path": str(path),
            "bytes": path.stat().st_size,
            "sha256": hashlib.file_digest(binary, "sha256").hexdigest(),
        }


def summarize(results):
    groups = {}
    for run in results:
        label = f"{run['workload']}/{run['scenario']}"
        metrics = groups.setdefault(label, {})
        for field in ("Rss", "Anonymous", "File_Rss", "Pss", "Peak_Rss"):
            metrics.setdefault(f"{field}_KiB", []).append(run["memory"][field])
            if run["workload"] == "memory" and run["sides"] and field != "Peak_Rss":
                growth = (run["memory"][field] - run["rss_main_only"][field]) / run[
                    "sides"
                ]
                metrics.setdefault(f"added_{field}_KiB_per_side", []).append(growth)
        metrics.setdefault("process_cpu_s", []).append(run["process_cpu_s"])
        metrics.setdefault("idle_cpu_pct", []).append(run["memory"]["idle_cpu_pct"])
        for sample in run["samples"]:
            action = sample.get("direction", sample.get("geometry", "interaction"))
            metrics.setdefault(f"{action}_ms", []).append(sample["latency_ms"])
            if "key_echo_ms" in sample:
                metrics.setdefault(f"{action}_echo_ms", []).append(
                    sample["key_echo_ms"]
                )
    return {
        label: {
            key: {
                "n": len(values),
                "p50": statistics.median(values),
                "p95": sorted(values)[math.ceil(len(values) * 0.95) - 1],
            }
            for key, values in metrics.items()
        }
        for label, metrics in groups.items()
    }


def run(args):
    selected = list(scenarios(args.workloads, args.sides, args.sizes))
    if not selected:
        raise ValueError(
            "no scenarios match the selected workloads, side counts, and sizes"
        )
    out = args.out_dir.resolve()
    out.mkdir(parents=True, exist_ok=False)
    builds = {}
    for label, path, source in (
        ("baseline", args.bin, args.source),
        ("candidate", args.candidate_bin, args.candidate_source),
    ):
        if path is not None:
            binary = path.resolve(strict=True)
            builds[label] = {
                "source": source,
                "pair": [
                    describe_binary(binary),
                    describe_binary(binary.with_name("codex-code-mode-host")),
                ],
                "runs": [],
            }
    cpu = Path("/proc/cpuinfo").read_text(encoding="utf-8")
    cpu_model = re.search(r"^model name\s*:\s*(.*)$", cpu, re.MULTILINE)
    report = {
        "schema": SCHEMA_VERSION,
        "argv": sys.argv,
        "driver_sha256": {
            name: hashlib.sha256(
                Path(__file__).with_name(name).read_bytes()
            ).hexdigest()
            for name in ("tui_bench.py", "tui_bench_fixture.py")
        },
        "environment": {
            "kernel": os.uname().release,
            "arch": os.uname().machine,
            "cpu_model": cpu_model[1] if cpu_model else None,
            "affinity": sorted(os.sched_getaffinity(0)),
            "python": sys.version,
        },
        "build_profile": args.profile,
        "target": args.target,
        "build_details": args.build_details,
        "builds": builds,
    }
    (out / "manifest.json").write_text(
        json.dumps(report, indent=2) + "\n", encoding="utf-8"
    )
    pair_index = 0
    for workload, scenario, sides, output_bytes in selected:
        for index in range(1, max(args.runs, 3 if workload == "startup" else 1) + 1):
            order = list(builds)
            if pair_index % 2:
                order.reverse()
            pair_index += 1
            for label in order:
                print(
                    f"{label}: {workload}/{scenario} run {index}",
                    file=sys.stderr,
                    flush=True,
                )
                folder = out / f"{workload}-{scenario}-{index}-{label}"
                result = run_case(
                    Path(builds[label]["pair"][0]["path"]),
                    workload,
                    scenario,
                    sides,
                    output_bytes,
                    folder,
                )
                record = result | dict(
                    workload=workload,
                    scenario=scenario,
                    run=index,
                    sides=sides,
                    output_bytes=output_bytes,
                )
                (folder / "result.json").write_text(
                    json.dumps(record) + "\n", encoding="utf-8"
                )
                builds[label]["runs"].append(record)
    for build in builds.values():
        if build["pair"] != [
            describe_binary(Path(binary["path"])) for binary in build["pair"]
        ]:
            raise RuntimeError("benchmark executable pair changed during the run")
        build["summary"] = summarize(build["runs"])
    (out / "report.json").write_text(
        json.dumps(report, indent=2) + "\n", encoding="utf-8"
    )
    print(out / "report.json")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--bin",
        type=Path,
        required=True,
        help="verified CLI with sibling codex-code-mode-host",
    )
    parser.add_argument(
        "--source",
        required=True,
        help="baseline source commit (recorded, not inferred)",
    )
    parser.add_argument(
        "--candidate-bin", type=Path, help="optional pair to alternate with baseline"
    )
    parser.add_argument("--candidate-source", help="candidate source commit")
    parser.add_argument(
        "--profile", required=True, help="Cargo build profile of both pairs"
    )
    parser.add_argument("--target", required=True, help="target triple of both pairs")
    parser.add_argument(
        "--build-details", help="toolchain, allocator and non-default build flags"
    )
    parser.add_argument(
        "--out-dir",
        type=Path,
        required=True,
        help="new directory for report and raw evidence",
    )
    parser.add_argument("--workloads", nargs="+", choices=WORKLOADS, default=WORKLOADS)
    parser.add_argument(
        "--sides", nargs="+", type=int, choices=(0, 1, 3), default=(0, 1, 3)
    )
    parser.add_argument(
        "--sizes",
        nargs="+",
        type=int,
        choices=(4095, 4096, 16384),
        default=(4095, 4096, 16384),
        help="command byte sizes for memory and switch workloads",
    )
    parser.add_argument(
        "--runs",
        type=int,
        default=1,
        help="fresh PTYs per scenario (at least three for startup)",
    )
    args = parser.parse_args()
    if sys.platform != "linux" or sys.version_info < (3, 11):
        parser.error("benchmark requires Linux and Python 3.11+")
    if args.runs < 1 or bool(args.candidate_bin) != bool(args.candidate_source):
        parser.error("--runs must be positive; specify both candidate flags or neither")
    try:
        run(args)
    except (OSError, RuntimeError, ValueError) as error:
        parser.exit(2, f"tui_bench: {error}\n")


if __name__ == "__main__":
    main()
