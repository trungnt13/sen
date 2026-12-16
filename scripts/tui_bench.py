#!/usr/bin/env python3
"""Run repeatable Linux PTY benchmarks against a SEN CLI and its companion host.

Each case gets an isolated home and synthetic rollouts. No user login or model
server is needed. RSS and CPU are for the interactive CLI PID, not its children.
Latency samples, benchmark metadata and terminal diagnostics are written to disk.
"""

import argparse
import csv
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
import uuid
from contextlib import nullcontext, suppress
from datetime import datetime, timedelta, timezone
from pathlib import Path


WORKLOADS = (
    "startup",
    "hydrate",
    "typing",
    "switch",
    "concurrency",
    "memory",
    "resize",
)
RSS_FIELDS = ("Rss", "Pss", "Anonymous", "File_Rss", "Private_Dirty", "Threads")
FRAME_END = b"\x1b[?2026l"
ANSI = re.compile(rb"\x1b\[[0-?]*[ -/]*[@-~]|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)")
CURSOR = re.compile(
    rb"\x1b\[(\d+);(\d+)H(?:\x1b\[\?25h)?(?=\x1b\[\?25h|\x1b\[\?2026l|$)"
)
POSITION_OR_QUERY = re.compile(rb"\x1b\[(?:(\d+);(\d+)H|(6n)|(c))")
SWITCH = b"\x1f"  # Legacy terminal encoding of Ctrl+/.
F4, F7, F8 = b"\x1bOS", b"\x1b[18~", b"\x1b[19~"
DOWN, ENTER, ESCAPE = b"\x1b[B", b"\r", b"\x1b"
HISTORY_FIRST, HISTORY_LAST = b"\x1b[1;5H", b"\x1b[1;5F"
MAIN_MARKER = b"BENCHMAIN"
SIDE_MARKERS = tuple(f"BENCHSIDE{i}".encode() for i in range(1, 4))
REPLAY_MARKER = "selected thread replay path"
SCHEMA_VERSION = 1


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
            RUST_LOG="codex_tui::app::session_lifecycle=debug",
            TERM="xterm-256color",
            SHELL="/bin/bash",
        )
        self.transcript = transcript.open("wb")
        self.pending = bytearray()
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

    def read_frames(self, deadline):
        self.check_alive()
        if not select.select([self.fd], [], [], max(0, deadline - time.perf_counter()))[
            0
        ]:
            return []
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
        frames = []
        while (position := self.pending.find(FRAME_END)) != -1:
            end = position + len(FRAME_END)
            frames.append((arrival, bytes(self.pending[:end])))
            del self.pending[:end]
        return frames

    def drain(self, seconds):
        deadline = time.perf_counter() + seconds
        frames = []
        while time.perf_counter() < deadline:
            frames.extend(self.read_frames(deadline))
        return frames

    def paint(self, label, predicate, *, start, follow=False, timeout=30):
        """Match an expected frame; for reflow/replay track subsequent major paints.

        Observe a full 400 ms after the last major frame without charging that
        observation window as latency. Ignore cursor-only and small status updates.
        """
        deadline = start + timeout
        first = last = None
        total_bytes = frames = 0
        tail = b""
        while time.perf_counter() < (
            min(deadline, last + 0.4) if follow and last else deadline
        ):
            target = min(deadline, last + 0.4) if follow and last else deadline
            for arrival, frame in self.read_frames(target):
                body = screen_text(frame)
                tail = (tail + body)[-2048:]
                total_bytes += len(frame)
                frames += 1
                if predicate(frame, body):
                    if first is None:
                        first = last = arrival
                    if not follow:
                        return {
                            "latency_ms": ms(start, first),
                            "pty_bytes": total_bytes,
                            "frames": frames,
                        }
                if first is not None and len(body.strip()) >= 80:
                    last = arrival
        if last is None or (follow and last + 0.4 > deadline):
            raise RuntimeError(
                f"no complete paint for {label}; see {self.transcript.name}; tail: {tail[-350:]!r}"
            )
        self.check_alive()
        return {
            "latency_ms": ms(start, last),
            "first_frame_ms": ms(start, first),
            "pty_bytes": total_bytes,
            "frames": frames,
        }

    def send(self, keys, label, predicate, *, follow=False, timeout=30):
        start = time.perf_counter()
        os.write(self.fd, keys)
        return self.paint(label, predicate, start=start, follow=follow, timeout=timeout)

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
                        r"^(\w+):\s+(\d+)(?: kB)?$", (proc / name).read_text(), re.M
                    )
                }
            )
        # smaps_rollup does not expose a File_Rss field on normal Linux kernels.
        # Use status's file-only RssFile, not Rss - Anonymous (which includes shmem).
        if "File_Rss" not in values:
            values["File_Rss"] = values["RssFile"]
        return {key: values[key] for key in RSS_FIELDS}

    def settled(self):
        before = self.cpu()
        start = time.perf_counter()
        self.drain(2)
        return {
            **self.memory(),
            "idle_cpu_pct": 100 * (self.cpu() - before) / (time.perf_counter() - start),
        }


def seed_rollout(
    home, workspace, index, turns, output_kib, parent=None, *, include_file_change
):
    """Write self-contained paginated rollouts using the durable SEN event shape."""
    thread_id = str(uuid.uuid4())
    clock = datetime.now(timezone.utc) - timedelta(minutes=5 - index)
    stamp = clock.isoformat(timespec="milliseconds")
    start_ms = int(clock.timestamp() * 1000)
    day = home / "sessions" / clock.strftime("%Y/%m/%d")
    day.mkdir(parents=True, exist_ok=True)
    route = day / f"rollout-{clock:%Y-%m-%dT%H-%M-%S}-{thread_id}.jsonl"
    marker = MAIN_MARKER.decode() if not index else SIDE_MARKERS[index - 1].decode()
    meta = dict(
        id=thread_id,
        session_id=parent or thread_id,
        timestamp=stamp,
        cwd=str(workspace),
        originator="codex-tui",
        cli_version="0.0.0",
        source="cli",
        model_provider="openai",
        history_mode="paginated",
        runtime_workspace_roots=[str(workspace)],
        thread_source="user" if parent is None else "tui_side_chat",
    )
    if parent:
        meta.update(
            forked_from_id=parent, attached_thread=True, forked_from_ordinal_exclusive=0
        )

    with route.open("w", encoding="utf-8") as rollout:
        ordinal = 0

        def record(kind, payload):
            nonlocal ordinal
            rollout.write(
                json.dumps(
                    dict(timestamp=stamp, ordinal=ordinal, type=kind, payload=payload)
                )
                + "\n"
            )
            ordinal += 1

        def message(role, text, item_id):
            record(
                "response_item",
                dict(
                    type="message",
                    id=item_id,
                    role=role,
                    content=[
                        dict(
                            type="output_text" if role == "assistant" else "input_text",
                            text=text,
                        )
                    ],
                ),
            )

        def event(kind, **fields):
            record("event_msg", dict(type=kind, **fields))

        def completed(kind, item_id, **fields):
            event(
                "item_completed",
                thread_id=thread_id,
                turn_id=turn_id,
                item=dict(type=kind, id=item_id, **fields),
                started_at_ms=start_ms,
                completed_at_ms=start_ms + 25,
            )

        record("session_meta", meta)
        if parent:
            message(
                "developer",
                "<side_conversation>\nThis is a side chat.\n</side_conversation>",
                str(uuid.uuid4()),
            )
            message(
                "user",
                "Side conversation boundary.\n\nInherited context is reference only.",
                str(uuid.uuid4()),
            )
        for turn in range(turns):
            turn_id, user_id, agent_id = (str(uuid.uuid4()) for _ in range(3))
            prompt = f"{marker} round {turn}: collect local measurements and summarize changes."
            answer = (
                f"{marker} finished round {turn}.\n\n"
                "```rust\nfn summarize(value: u32) -> u32 { value + 1 }\n```\n\n"
                "```python\nfor sample in range(3):\n    print(sample)\n```\n\n"
                "```diff\n--- a/bench.txt\n+++ b/bench.txt\n@@ -1 +1 @@\n-old\n+new\n```"
            )
            event(
                "task_started",
                turn_id=turn_id,
                started_at=start_ms // 1000,
                model_context_window=258400,
                collaboration_mode_kind="default",
            )
            message("user", prompt, user_id)
            completed(
                "UserMessage",
                user_id,
                content=[dict(type="text", text=prompt)],
                text_elements=[],
            )
            for call in range(50):
                command = f"printf sample-{index}-{turn}-{call}"
                line = f"sample-{index}-{turn}-{call}: result from worker {call:02d}\n"
                size = output_kib * 1024
                output = (line * (size // len(line) + 1))[:size]
                completed(
                    "CommandExecution",
                    f"exec-{uuid.uuid4()}",
                    process_id=str(10000 + call),
                    command=["/bin/bash", "-lc", command],
                    cwd=workspace.as_uri(),
                    parsed_cmd=[dict(type="unknown", cmd=command)],
                    source="unified_exec_startup",
                    status="completed",
                    aggregated_output=output,
                    exit_code=0,
                    duration=dict(secs=0, nanos=25_000_000),
                )
            if include_file_change:
                completed(
                    "FileChange",
                    str(uuid.uuid4()),
                    status="completed",
                    changes={
                        str(workspace / "bench.txt"): dict(
                            type="update", unified_diff="@@ -1 +1 @@\n-old\n+new\n"
                        )
                    },
                )
            message("assistant", answer, agent_id)
            completed(
                "AgentMessage", agent_id, content=[dict(type="Text", text=answer)]
            )
            event(
                "task_complete",
                turn_id=turn_id,
                last_agent_message=answer,
                started_at=start_ms // 1000,
                completed_at=start_ms // 1000 + 1,
                duration_ms=1000,
            )
    return thread_id


def prepare_case(case, workload, sides, output_kib):
    home = case / "codex"
    workspace = case / "work"
    home.mkdir()
    workspace.mkdir()
    (home / "auth.json").write_text(
        json.dumps({"OPENAI_API_KEY": "sk-tui-bench-local-only"}), encoding="utf-8"
    )
    (home / "config.toml").write_text(
        f"""
cli_auth_credentials_store = "file"
check_for_update_on_startup = false
diagnostic_log_capture = {str(workload == "switch").lower()}
log_dir = {json.dumps(str(case / "logs"))}
approval_policy = "never"
sandbox_mode = "workspace-write"
[projects.{json.dumps(str(workspace))}]
trust_level = "trusted"
[features]
side_workspace = true
# On SEN this is the name checked by LocalSettings::workspace_enabled.
tui_workspace = true
plugins = false
remote_models = false
[auto_rename]
enabled = false
[tui]
fullscreen_transcript = true
alternate_screen = "always"
animations = false
disable_paste_burst = true
collapse_tool_calls = true
[tui.keymap.global]
focus_sidebar_tabs = ["f8"]
sidebar_down = ["f7"]
""",
        encoding="utf-8",
    )
    if workload == "startup":
        return None
    # PR #431 counts commands across the scenario, while hydrate uses the fixed
    # main/side turn counts. Keep s0/s3 memory comparisons at 2,400 commands each.
    if workload == "memory":
        main_turns = 12 if sides == 3 else 48
        side_turns = 12
    else:
        main_turns, side_turns = 24, 12
    # Keep F4's latest activity on the command group in typing cases. The
    # Markdown diff remains in every fixture, alongside the synthetic edit elsewhere.
    include_file_change = workload != "typing"
    thread_id = seed_rollout(
        home,
        workspace,
        0,
        main_turns,
        output_kib,
        include_file_change=include_file_change,
    )
    for index in range(1, sides + 1):
        seed_rollout(
            home,
            workspace,
            index,
            side_turns,
            output_kib,
            thread_id,
            include_file_change=include_file_change,
        )
    return thread_id


def focused(frame, *, side, cols=172, rows=46):
    positions = CURSOR.findall(frame)
    if not positions:
        return False
    row, col = (int(value) for value in positions[-1])
    return rows - 10 < row <= rows and (col > cols // 2) == side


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
        lambda _, body: marker in body,
        follow=True,
    )


def activate_sides(terminal, sides, *, load_history=False):
    samples = []
    for index, marker in enumerate(SIDE_MARKERS[:sides]):
        if index:
            terminal.send(
                SWITCH,
                "return to Main",
                lambda f, _: focused(f, side=False),
                follow=True,
            )
        terminal.send(
            F8,
            "saved side-chat chooser",
            lambda _, body: SIDE_MARKERS[sides - 1] in body,
            follow=True,
        )
        if index:
            # The chooser remembers the previous selection when reopened.
            terminal.send(
                DOWN, "select next saved side chat", lambda _, body: marker in body
            )
        sample = terminal.send(
            ENTER,
            f"hydrate {marker.decode()}",
            lambda frame, body: (
                focused(frame, side=True)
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
            lambda f, _: focused(f, side=False, cols=144, rows=42),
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
            lambda _, body: body.strip().startswith(key),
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
    # Start focused on the last attached side chat. Both paths are warmed twice.
    samples = []
    for index in range(-4, 32):
        side = index % 2 == 1
        cpu = terminal.cpu()
        sample = terminal.send(
            SWITCH,
            "Ctrl+/ focus switch",
            lambda f, _: focused(f, side=side),
            follow=True,
        )
        if index >= 0:
            samples.append(
                sample
                | {
                    "direction": "to_side" if side else "to_main",
                    "cpu_ms": ms(cpu, terminal.cpu()),
                }
            )
    if sides > 1:
        for i in range(12):
            marker = SIDE_MARKERS[i % sides]
            cpu = terminal.cpu()
            sample = terminal.send(
                F7,
                "F7 side tab step",
                lambda frame, body: focused(frame, side=True) and marker in body,
                follow=True,
            )
            samples.append(
                sample
                | {"direction": "next_side_tab", "cpu_ms": ms(cpu, terminal.cpu())}
            )
    cpu_average = statistics.mean(sample["cpu_ms"] for sample in samples)
    return {
        "samples": samples,
        "cpu_ms_per_switch": cpu_average,
        "rss_before": start_rss,
    }


def resize(terminal, sides):
    samples = []
    # The first transition changes width only: do not accidentally fix that case
    # by sending a different height or a keyboard shortcut to trigger the redraw.
    targets = [(115, 28), (172, 46), (120, 34), (172, 46)]
    if sides:
        terminal.send(
            SWITCH,
            "focus Main before resizing",
            lambda f, _: focused(f, side=False),
            follow=True,
        )
        targets.insert(0, (90, 28))
    previous = "172x46" if sides else "90x28"
    for cols, rows in targets:
        start = time.perf_counter()
        terminal._set_size(terminal.fd, cols, rows)
        sample = terminal.paint(
            f"resize to {cols}x{rows}",
            lambda frame, body: (
                focused(frame, side=False, cols=cols, rows=rows) and MAIN_MARKER in body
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


def concurrency(terminal, case):
    samples = []
    rss_before = terminal.memory()
    # Use only synthetic local commands. A file barrier proves overlap rather
    # than assuming both jobs started because Enter was pressed in each pane.
    for pane, other in [("S", "M"), ("M", "S")]:
        command = (
            f"!touch bench-start-{pane}; for i in $(seq 1 200); do "
            f"test ! -e bench-start-{other} || break; sleep 0.05; done; "
            f"for n in $(seq 1 200); do printf '{pane}_%03d\\n' \"$n\"; "
            "if [ $((n % 10)) -eq 0 ]; then sleep 0.4; fi; done; "
            f"printf 'BENCH-LIVE-%s-DONE\\n' {pane}; touch bench-end-{pane}"
        )
        os.write(terminal.fd, b"\x1b[200~" + command.encode() + b"\x1b[201~")
        terminal.drain(0.25)
        os.write(terminal.fd, ENTER)
        if pane == "S":
            terminal.drain(0.3)
            terminal.send(
                SWITCH,
                "focus Main during live command",
                lambda f, _: focused(f, side=False),
                follow=True,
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
        result = terminal.send(
            SWITCH, "live Ctrl+/", lambda f, _: focused(f, side=side), follow=True
        )
        key = b"Z"
        typing_result = terminal.send(
            key,
            "live echo",
            lambda frame, body: key in body and focused(frame, side=side),
            timeout=3,
        )
        os.write(terminal.fd, b"\x7f")
        terminal.drain(0.1)
        samples.append(
            result
            | {
                "direction": "to_side" if side else "to_main",
                "key_echo_ms": typing_result["latency_ms"],
                "cpu_ms": ms(cpu, terminal.cpu()),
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
        for _, frame in terminal.read_frames(deadline):
            body = screen_text(frame)
            pending -= {token for token in pending if token in body}
    if pending:
        raise RuntimeError(
            f"missing screen output {pending}; see {terminal.transcript.name}"
        )
    terminal.drain(0.4)
    # Check every line, in order, and check its exit status in the durable events.
    outputs = {}
    for path in (case / "codex" / "sessions").rglob("*.jsonl"):
        with path.open(encoding="utf-8") as rollout:
            for line in rollout:
                if '"source":"user_shell"' not in line.replace(" ", ""):
                    continue
                item = json.loads(line).get("payload", {}).get("item", {})
                output = item.get("aggregated_output") or ""
                if item.get("exit_code") == 0 and output:
                    outputs[output[0]] = output.splitlines()
    for pane in ("M", "S"):
        expected = [f"{pane}_{i:03d}" for i in range(1, 201)] + [
            f"BENCH-LIVE-{pane}-DONE"
        ]
        if outputs.get(pane) != expected:
            raise RuntimeError(
                f"corrupt or missing {pane} command output; see {terminal.transcript.name}"
            )
    return {
        "samples": samples,
        "rss_before": rss_before,
        "rss_live": rss_live,
        "verified_output_lines": 400,
    }


def scenarios(workloads, sides):
    for workload in workloads:
        if workload == "startup":
            yield workload, "cold", 0, 0
            continue
        for side_count in sides:
            if workload in ("switch", "concurrency") and not side_count:
                continue
            if workload == "memory" and side_count == 1:
                continue
            if workload == "memory":
                for size in (4, 16):
                    yield workload, f"s{side_count}-{size}KiB", side_count, size
            elif workload == "typing" and not side_count:
                for mode in ("folded", "expanded"):
                    yield workload, f"s0-{mode}", 0, 16
            else:
                yield workload, f"s{side_count}", side_count, 16


def run_case(binary, workload, scenario, sides, output_kib, evidence):
    evidence.mkdir()
    with tempfile.TemporaryDirectory(prefix="sen-tui-bench-") as temp:
        case = Path(temp)
        thread_id = prepare_case(case, workload, sides, output_kib)
        size = (
            (90, 28)
            if workload == "resize" and not sides
            else (144, 42)
            if workload == "typing" and not sides
            else (172, 46)
        )
        contents = ""
        terminal = Terminal(binary, case, thread_id, size, evidence / "terminal.pty")
        try:
            initial = terminal.paint(
                "initial interactive frame",
                (
                    lambda f, body: (
                        focused(f, side=False)
                        and b"Ask SEN" in body
                        and b"loading" not in body
                    )
                )
                if workload == "startup"
                else (
                    lambda f, body: (
                        MAIN_MARKER in body
                        and focused(f, side=False, cols=size[0], rows=size[1])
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
            load_history = workload in ("memory", "switch")
            if load_history:
                load_retained_history(terminal, MAIN_MARKER)
            main_rss = terminal.memory()
            opened = activate_sides(terminal, sides, load_history=load_history)
            details = {"samples": [initial]}
            if workload == "hydrate":
                details["samples"] = [
                    initial
                    | {
                        "latency_ms": initial["latency_ms"]
                        + sum(s["latency_ms"] for s in opened)
                    }
                ]
            elif workload == "typing":
                details = typing(terminal, scenario == "s0-expanded")
            elif workload == "switch":
                details = switch(terminal, sides)
            elif workload == "resize":
                details = resize(terminal, sides)
            elif workload == "concurrency":
                details = concurrency(terminal, case)
            elif workload == "memory":
                details = {"samples": []}
            settled = terminal.settled()
            terminal.check_alive()
            result = details | {
                "memory": settled,
                "rss_main_only": main_rss,
                "initial": initial,
                "side_hydration": opened,
            }
        finally:
            try:
                cleanup = (
                    suppress(OSError, RuntimeError)
                    if sys.exc_info()[0]
                    else nullcontext()
                )
                with cleanup:
                    terminal.close()
            finally:
                cleanup = suppress(OSError) if sys.exc_info()[0] else nullcontext()
                with cleanup:
                    log = case / "logs" / "codex-tui.log"
                    if log.is_file():
                        contents = log.read_text(encoding="utf-8", errors="replace")
                        (evidence / log.name).write_text(contents, encoding="utf-8")
    if workload == "switch":
        replay_lines = [line for line in contents.splitlines() if REPLAY_MARKER in line]
        result.update(
            replay_log_found=(evidence / "codex-tui.log").is_file(),
            replay_path_count=len(replay_lines),
            restored_parked_count=sum(
                "restored_parked=true" in line for line in replay_lines
            ),
        )
    return result


def describe_binary(path):
    if not os.access(path, os.X_OK):
        raise ValueError(f"missing or non-executable benchmark binary: {path}")
    digest = hashlib.sha256()
    with path.open("rb") as binary:
        for chunk in iter(lambda: binary.read(1 << 20), b""):
            digest.update(chunk)
    return {
        "path": str(path),
        "bytes": path.stat().st_size,
        "sha256": digest.hexdigest(),
    }


def latency_stats(values):
    # Nearest-rank p95 stays inside the observed range, including three cold starts.
    if not values:
        return {}
    ordered = sorted(values)
    return {
        "n": len(values),
        "p50_ms": statistics.median(values),
        "p95_ms": ordered[math.ceil(0.95 * len(values)) - 1],
        "mean_ms": statistics.mean(values),
    }


def write_csv(path, rows):
    columns = list(dict.fromkeys(key for row in rows for key in row))
    with path.open("w", encoding="utf-8", newline="") as output:
        writer = csv.DictWriter(output, fieldnames=columns)
        writer.writeheader()
        writer.writerows(rows)


def run(args):
    binary = args.bin.resolve(strict=True)
    host = binary.with_name("codex-code-mode-host")
    binaries = {
        "codex": describe_binary(binary),
        "codex-code-mode-host": describe_binary(host),
    }
    selected = list(scenarios(args.workloads, args.sides))
    if not selected:
        raise ValueError("no scenarios match the selected workloads and side counts")
    out = args.out_dir.resolve()
    evidence = out / args.tag
    evidence.mkdir(parents=True, exist_ok=False)
    measurements = []
    summary = []
    raw_csv = {}
    pooled = {}
    for workload, scenario, sides, output_kib in selected:
        for index in range(
            1, (max(3, args.runs) if workload == "startup" else args.runs) + 1
        ):
            print(
                f"{args.tag}: {workload}/{scenario} run {index}",
                file=sys.stderr,
                flush=True,
            )
            case_dir = evidence / f"{workload}-{scenario}-{index}"
            result = run_case(
                binary,
                workload,
                scenario,
                sides,
                output_kib,
                case_dir,
            )
            tags = {
                "tag": args.tag,
                "workload": workload,
                "scenario": scenario,
                "run": index,
                "sides": sides,
                "output_kib": output_kib,
            }
            measurements.append(tags | result)
            (case_dir / "result.json").write_text(
                json.dumps(tags | result) + "\n", encoding="utf-8"
            )
            totals = {
                key: value
                for key, value in result.items()
                if isinstance(value, (int, float, str))
            }
            totals.update(result["memory"])
            totals.update(
                {
                    f"before_{key}": value
                    for key, value in result.get(
                        "rss_before", result["rss_main_only"]
                    ).items()
                }
            )
            totals.update(
                {
                    f"live_{key}": value
                    for key, value in result.get("rss_live", {}).items()
                }
            )
            if sides and workload == "memory":
                totals.update(
                    {
                        f"growth_per_side_{key}": (
                            result["memory"][key] - result["rss_main_only"][key]
                        )
                        / sides
                        for key in RSS_FIELDS
                        if key != "Threads"
                    }
                )
            totals.update(
                {f"{name}_bytes": data["bytes"] for name, data in binaries.items()}
            )
            totals.update(
                {f"{name}_sha256": data["sha256"] for name, data in binaries.items()}
            )
            samples = result["samples"]
            values = [sample["latency_ms"] for sample in samples]
            if values:
                pooled.setdefault((workload, scenario), []).extend(values)
            summary.append(
                tags
                | totals
                | latency_stats(values)
                | {
                    "pty_bytes": sum(sample["pty_bytes"] for sample in samples),
                    "frames": sum(sample["frames"] for sample in samples),
                }
            )
            rows = raw_csv.setdefault(workload, [])
            rows.extend(
                tags | totals | {"sample": i} | sample
                for i, sample in enumerate(samples or [{}], 1)
            )
    data = {
        "schema": SCHEMA_VERSION,
        "tag": args.tag,
        "binaries": binaries,
        "results": measurements,
        "units": {
            "rss": "KiB (Linux procfs; File_Rss = status RssFile)",
            "latency": "ms",
            "cpu": "CLI process only",
        },
        "host": {
            "kernel": os.uname().release,
            "arch": os.uname().machine,
            "affinity": sorted(os.sched_getaffinity(0)),
        },
    }
    if binaries != {
        "codex": describe_binary(binary),
        "codex-code-mode-host": describe_binary(host),
    }:
        raise RuntimeError(
            "benchmark binary pair changed during the run; use a stable copy"
        )
    (out / f"{args.tag}.json").write_text(
        json.dumps(data, indent=2) + "\n", encoding="utf-8"
    )
    summary.extend(
        {"tag": args.tag, "workload": workload, "scenario": scenario, "run": "all"}
        | latency_stats(values)
        for (workload, scenario), values in pooled.items()
    )
    for directory in (out, evidence):
        write_csv(directory / "summary.csv", summary)
        for workload, rows in raw_csv.items():
            write_csv(directory / f"{workload}.csv", rows)
    print(out / f"{args.tag}.json")
    return 0


def comparison_metrics(data):
    metrics = {}
    for name, binary in data["binaries"].items():
        metrics["binary", f"{name} size (MiB)"] = binary["bytes"] / (1 << 20)
    scenarios_by_name = {}
    for result in data["results"]:
        scenarios_by_name.setdefault(
            (result["workload"], result["scenario"]), []
        ).append(result)
    for (workload, scenario), runs in scenarios_by_name.items():
        name = f"{workload}/{scenario}"
        memory_groups = [(name, "memory")]
        if workload == "concurrency":
            memory_groups.append((f"{name}/live", "rss_live"))
        for group, source in memory_groups:
            for field, label in (
                ("Rss", "Total RSS"),
                ("Anonymous", "Anonymous RSS"),
                ("File_Rss", "File RSS"),
                ("Pss", "Pss"),
            ):
                metrics[group, f"{label} (MiB)"] = (
                    statistics.median(row[source][field] for row in runs) / 1024
                )
        latency_groups = {}
        for result in runs:
            for sample in result["samples"]:
                group = sample.get("geometry") or sample.get("direction", "")
                latency_groups.setdefault(group, []).append(sample["latency_ms"])
                if workload == "concurrency":
                    latency_groups.setdefault(f"{group}/key_echo", []).append(
                        sample["key_echo_ms"]
                    )
        for group, values in latency_groups.items():
            stats = latency_stats(values)
            label = f"{name}/{group}" if group else name
            metrics[label, "Latency p50 (ms)"] = stats["p50_ms"]
            metrics[label, "Latency p95 (ms)"] = stats["p95_ms"]
    return metrics


def compare(args):
    base, cand = [
        json.loads(path.read_text(encoding="utf-8")) for path in (args.base, args.cand)
    ]
    if base.get("schema") != SCHEMA_VERSION or cand.get("schema") != SCHEMA_VERSION:
        raise ValueError("incompatible benchmark schema")
    bm, cm = comparison_metrics(base), comparison_metrics(cand)
    if bm.keys() != cm.keys():
        raise ValueError(
            f"different scenarios/metrics; only in base: {sorted(bm.keys() - cm.keys())}; "
            f"only in candidate: {sorted(cm.keys() - bm.keys())}"
        )
    lines = [
        f"# TUI benchmark: `{base['tag']}` → `{cand['tag']}`",
        "",
        "| Scenario | Metric | Base | Candidate | Δ | Check |",
        "| --- | --- | ---: | ---: | ---: | --- |",
    ]
    failures = 0
    for scenario, metric in bm:
        before, after = bm[scenario, metric], cm[scenario, metric]
        if before == 0:
            delta = 0 if after == 0 else math.inf
        else:
            delta = 100 * (after / before - 1)
        limit = None
        if metric.startswith(("Total RSS", "Anonymous RSS", "File RSS")):
            limit = args.max_rss_reg_pct
            if metric.startswith("Anonymous RSS") and scenario.startswith(
                ("memory/", "hydrate/")
            ):
                if args.target_anon_rss_reduction_pct is not None:
                    limit = -args.target_anon_rss_reduction_pct
        if metric.startswith("Latency"):
            limit = args.max_lat_reg_pct
            if args.target_lat_improvement_pct is not None:
                limit = -args.target_lat_improvement_pct
        failed = limit is not None and delta > limit
        failures += failed
        check = (
            "—" if limit is None else f"{'FAIL' if failed else 'PASS'} (≤{limit:+g}%)"
        )
        lines.append(
            f"| {scenario} | {metric} | {before:.2f} | {after:.2f} | {delta:+.2f}% | {check} |"
        )
    if base["host"] != cand["host"]:
        lines.extend(
            ["", "**Warning:** host kernel, CPU affinity, or architecture differs."]
        )
    lines.extend(["", f"Regression and target violations: **{failures}**."])
    report = "\n".join(lines) + "\n"
    print(report, end="")
    if args.out:
        args.out.write_text(report, encoding="utf-8")
    return int(bool(failures))


def choices(value, allowed, conversion=str):
    converted = tuple(dict.fromkeys(conversion(item) for item in value.split(",")))
    if any(item not in allowed for item in converted):
        raise argparse.ArgumentTypeError(
            f"expected comma-separated values from {', '.join(map(str, allowed))}"
        )
    return converted


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    benchmark = commands.add_parser(
        "run", help="measure a CLI/helper pair in fresh PTYs"
    )
    benchmark.add_argument("--bin", type=Path, required=True)
    benchmark.add_argument("--tag", required=True)
    benchmark.add_argument(
        "--out-dir",
        type=Path,
        required=True,
        help="write JSON, latest-run CSVs, and per-tag terminal logs here",
    )
    benchmark.add_argument(
        "--workloads",
        type=lambda value: WORKLOADS if value == "all" else choices(value, WORKLOADS),
        default=WORKLOADS,
    )
    benchmark.add_argument(
        "--sides", type=lambda value: choices(value, (0, 1, 3), int), default=(0, 1, 3)
    )
    benchmark.add_argument(
        "--runs",
        type=int,
        default=1,
        help="runs per scenario (at least three for cold startup)",
    )
    comparison = commands.add_parser(
        "compare", help="report baseline vs candidate and fail on regressions"
    )
    comparison.add_argument("--base", type=Path, required=True)
    comparison.add_argument("--cand", type=Path, required=True)
    comparison.add_argument("--out", type=Path)
    comparison.add_argument("--max-rss-reg-pct", type=float, default=5)
    comparison.add_argument("--max-lat-reg-pct", type=float, default=10)
    comparison.add_argument("--target-anon-rss-reduction-pct", type=float)
    comparison.add_argument("--target-lat-improvement-pct", type=float)
    args = parser.parse_args()
    try:
        if args.command == "run":
            if sys.platform != "linux":
                raise ValueError("run requires Linux procfs")
            if args.runs < 1 or not re.fullmatch(
                r"[A-Za-z0-9][A-Za-z0-9_.-]*", args.tag
            ):
                raise ValueError(
                    "--runs must be positive and --tag must be a simple filename label"
                )
            return run(args)
        for threshold in (
            args.max_rss_reg_pct,
            args.max_lat_reg_pct,
            args.target_anon_rss_reduction_pct,
            args.target_lat_improvement_pct,
        ):
            if threshold is not None and (
                not math.isfinite(threshold) or threshold < 0
            ):
                raise ValueError("comparison thresholds must be nonnegative and finite")
        return compare(args)
    except (OSError, ValueError, RuntimeError) as error:
        parser.exit(2, f"tui_bench: {error}\n")


if __name__ == "__main__":
    raise SystemExit(main())
