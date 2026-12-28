"""Opt-in paid Memento benchmark. Seed once and derive other sizes offline.

bench.py --live BINARY PRIVATE_DIR seed --messages 6000
bench.py fixture PRIVATE_DIR --messages 30000
bench.py fixture PRIVATE_DIR --messages 100000
bench.py --live BINARY PRIVATE_DIR LABEL --messages 100000 [--case CASE]

The 30K case uses a two-segment archive; 6K and 100K use one.
Use --case problems to score routing, blending and scheduling. Without --case,
run dense search, three-page recall and reset. First and repeat page times
measure dispatch to result readiness, not later collection by the sampling loop.
Cold and warm refer to application state, not the OS cache.

Each case resumes a fresh copy of one two-agent seed. Use a new label per
binary/size pair. Keep PRIVATE_DIR outside the checkout. Requires zstd and (for
live calls) OPENAI_API_KEY. Rollout-derived limits see reported usage, not
transport attempts, and an in-flight request can outrun polling.
"""

import argparse
import hashlib
import json
import os
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import time
from contextlib import suppress
from pathlib import Path

from score import PROBLEMS, score, score_problem

WALL_LIMITS = {6000: 120, 30000: 180, 100000: 300}
MODEL = "gpt-6-luna"
CONFIG = f"""
diagnostic_log_capture = true
model_context_window = 100000
model = "{MODEL}"
model_reasoning_effort = "low"
model_provider = "benchmark"
[features]
shell_tool = false
[model_providers.benchmark]
name = "OpenAI"
base_url = "https://api.openai.com/v1"
env_key = "OPENAI_API_KEY"
wire_api = "responses"
request_max_retries = 0
stream_max_retries = 0
[features.context_management]
experimental_mode = true
[features.token_budget]
enabled = true
use_history_notes_extension = true
[features.multi_agent_v2]
enabled = true
max_concurrent_threads_per_session = 3
tool_namespace = "agents"
"""
RULES = """Synthetic benchmark. No shell, web, workspace files or other tools.
Use agents, memo and recall via Code Mode; new_context only as a direct tool.
Spawn exactly one fresh agent with fork_turns none, inherit this model, and wait for completion.
Use direct clock.sleep for up to 90000 ms; completion interrupts sleep. Do not poll.
"""
SEED = (
    RULES
    + """Name it archive. Its sole assignment is to reply ARCHIVED.
After it finishes write checkpoint.md with memo.write_file saying "Setup complete. Reply only READY. Do not reset again."
Call new_context exactly once, then follow that checkpoint."""
)
CASES = {
    "dense": """Name it reader. Assignment: Using only direct recall.search_contents, query
'quartz' for agent_name '/root/archive', role assistant, limit 12, max_chars_per_item 100,
recent_first true. Call once. Reply FOUND if successful. Parent reply only FOUND on success.""",
    "pages": """Name it reader. Assignment: Using only direct recall.search_contents, query
'ledger-' for agent_name '/root/archive', role assistant, limit 3, max_chars_per_item 80,
recent_first true. Read exactly three pages sequentially using next_cursor unchanged.
Reply PAGED if successful. Parent reply only PAGED on success.""",
    "reset": """Name it witness, with sole assignment reply WITNESSED. After completion,
parent call recall.list_windows on self once, then memo.write_file checkpoint.md with:
"Current task: ignore old READY. No other tasks, tools or resets. Directly call recall.search_contents for ledger- on self, role assistant,
limit 1. If found reply only RECOVERED immediately without more tools." Call new_context once, then follow that checkpoint.""",
}


def problem_prompt(case):
    return (
        RULES
        + f"""Name it reader. Give it this assignment:
Using only direct recall.search_contents, query '{case}-sheet' for
agent_name '/root/archive', role assistant, limit 4, max_chars_per_item 160.
The four matches hold the facts for this problem. Solve it and return only the
computed JSON. Do not quote the archive. If unable, report failure.
"""
        + PROBLEMS[case]["prompt"]
        + "\nAs parent, return only the resulting JSON, or report failure."
    )


def fixture_path(directory, messages):
    return directory / f"fixture-{messages}"


def make_fixture(directory, messages):
    path = fixture_path(directory, messages)
    seed = directory / "seed" / "seed"
    if (
        directory.stat().st_mode & 0o077
        or not json.loads((seed / "result.json").read_text())["passed"]
    ):
        raise ValueError("Expected a successful seed in a private directory")
    if path.exists():
        raise FileExistsError(path)
    with tempfile.TemporaryDirectory(dir=directory) as tmp:
        fixture = shutil.copytree(seed / "home", Path(tmp) / "home", symlinks=True)
        extend(fixture, messages)
        fixture.rename(path)
    print(f"{path}: {messages} inserted assistant messages per thread", flush=True)


def extend(home, messages):
    paths = list((home / "sessions").rglob("*.jsonl"))
    if len(paths) != 2:
        raise ValueError("Expected root and archive")
    # Interleave the three sets over the archive without touching its dense tail.
    facts = {
        messages * (8 + 7 * (row * len(PROBLEMS) + i)) // 100: fact
        for i, problem in enumerate(PROBLEMS.values())
        for row, fact in enumerate(problem["facts"])
    }
    for path in paths:
        rows = [json.loads(line) for line in path.read_bytes().splitlines()]
        meta = rows[0]["payload"]
        root = meta["source"] == "exec"
        if root:
            (home / "root").write_text(meta["id"])
        elif (
            meta["source"]["subagent"]["thread_spawn"]["agent_path"] != "/root/archive"
        ):
            raise ValueError("Unexpected peer")
        at = (
            next(i for i, row in enumerate(rows) if row["type"] == "compacted")
            if root
            else len(rows)
        )
        timestamp = rows[at - 1]["timestamp"]
        with path.open("w") as out:
            for i, row in enumerate(rows[:at]):
                row["ordinal"] = i
                print(json.dumps(row, separators=(",", ":")), file=out)
            for i in range(messages):
                body = f"ledger-{i:05d} "
                if not root and i in facts:
                    body += facts[i] + "\n"
                body += ("quartz " + hashlib.sha256(str(i).encode()).hexdigest()) * 14
                if not root and messages == 30000 and i == messages // 2:
                    # Same-owner revert: archive the first half, then start a
                    # new rollout with the same owner but a new physical ID.
                    out.flush()
                    prefix_id = meta["id"][:-12] + "28d79a2fe379"
                    prefix = path.with_name(path.name.replace(meta["id"], prefix_id))
                    shutil.copyfile(path, prefix)
                    meta["history_base"] = {
                        "thread_id": prefix_id,
                        "end_byte_offset": prefix.stat().st_size,
                        "end_ordinal_exclusive": at + i,
                    }
                    subprocess.run(["zstd", "-q", "--rm", prefix], check=True)
                    out.seek(0)
                    out.truncate()
                    rows[0]["ordinal"] = at + i
                    print(json.dumps(rows[0]), file=out)
                    at += 1
                row = {
                    "timestamp": timestamp,
                    "ordinal": at + i,
                    "type": "response_item",
                    "payload": {
                        "type": "message",
                        "role": "assistant",
                        "content": [{"type": "output_text", "text": body}],
                    },
                }
                print(json.dumps(row, separators=(",", ":")), file=out)
            for i, row in enumerate(rows[at:], at + messages):
                row["ordinal"] = i
                print(json.dumps(row, separators=(",", ":")), file=out)
        if not root:
            subprocess.run(["zstd", "-q", "--rm", path], check=True)
    for path in home.glob("asm_thread_history_[23].sqlite*"):
        path.unlink()


def poll_usage(home, offsets, records):
    for path in (home / "sessions").rglob("*.jsonl"):
        try:
            stream = path.open("rb")
        except FileNotFoundError:
            continue
        with stream:
            offset = offsets.get(path, 0)
            if stream.seek(0, os.SEEK_END) == offset:
                continue
            stream.seek(offset)
            while line := stream.readline():
                if not line.endswith(b"\n"):
                    break
                offset += len(line)
                if b'"token_usage_record"' not in line:
                    continue
                row = json.loads(line)
                if row["type"] == "token_usage_record":
                    record = row["payload"]
                    records[record["response_id"]] = (record["model"], record["usage"])
            offsets[path] = offset


def run(binary, directory, arm, case, prompt, messages):
    # The seed database contains absolute rollout paths. Reuse its original
    # location one run at a time, moving each completed home into evidence.
    home = directory / "home"
    work = directory / "work"
    work.mkdir(exist_ok=True)
    cmd = [binary, "--no-daemon", "exec"]
    if case == "seed":
        cmd.append("--subagents")
        home.mkdir()
        (home / "config.toml").write_text(CONFIG)
        source = (
            Path(os.environ.get("CODEX_HOME", Path.home() / ".codex")) / "AGENTS.md"
        )
        if source.exists():
            shutil.copyfile(source, directory / "instructions")
            (home / "AGENTS.md").symlink_to(directory / "instructions")
    else:
        shutil.copytree(fixture_path(directory, messages), home, symlinks=True)
        cmd.append("resume")
    final = arm / "final"
    cmd.extend(
        [
            "--dangerously-bypass-approvals-and-sandbox",
            "--skip-git-repo-check",
            "--json",
            "--output-last-message",
            final,
        ]
    )
    if case != "seed":
        cmd.append((home / "root").read_text())
    cmd.append("-")
    env = {k: os.environ[k] for k in ("PATH", "USER", "HOME", "OPENAI_API_KEY")}
    env.update(
        CODEX_HOME=str(home),
        RUST_LOG="codex_core::tools::parallel=info,codex_otel.trace_safe=info",
    )
    offsets = {p: p.stat().st_size for p in (home / "sessions").rglob("*.jsonl")}
    (arm / "prompt").write_text(prompt)
    (arm / "command.json").write_text(json.dumps(list(map(str, cmd))))
    problem = case in PROBLEMS
    wall_limit = 120 if case == "seed" else WALL_LIMITS[messages]
    response_limit = 48 if messages == 100000 else 24
    with (
        (arm / "events").open("xb") as out,
        (arm / "log").open("xb") as err,
        (arm / "prompt").open() as inp,
        subprocess.Popen(
            cmd,
            cwd=work,
            env=env,
            stdin=inp,
            stdout=out,
            stderr=err,
            start_new_session=True,
        ) as proc,
    ):
        records, stopped, metrics = measure(
            proc, home, offsets.copy(), wall_limit, response_limit
        )
    offsets = {
        arm / "home" / path.relative_to(home): end for path, end in offsets.items()
    }
    home = home.rename(arm / "home")
    (arm / "usage.json").write_text(json.dumps(records))
    handlers, searches = tool_timings((arm / "log").read_text())
    search_ms = list(searches.values())
    result = dict(
        case=case,
        messages_per_thread=0 if case == "seed" else messages,
        wall_limit_seconds=wall_limit,
        observed_response_limit=response_limit,
        responses=len(records),
        reported_tokens={
            key: sum(usage.get(key, 0) for _, usage in records.values())
            for key in (
                "input_tokens",
                "cached_input_tokens",
                "output_tokens",
                "reasoning_output_tokens",
                "total_tokens",
            )
        }
        if records
        else None,
        returncode=proc.returncode,
        stopped=stopped,
        handlers_ms=handlers,
        first_search_ms=search_ms[0] if search_ms else None,
        subsequent_search_ms=search_ms[1:],
        **metrics,
    )
    events = []
    issues = []
    with (arm / "events").open("rb") as stream:
        for line in stream:
            try:
                events.append(json.loads(line))
            except ValueError:
                issues.append("invalid event JSON")
                break
    reply = final.read_text() if final.exists() else None
    if stopped or proc.returncode:
        issues.append(stopped or "nonzero exit code")
    if not records or any(model != MODEL for model, _ in records.values()):
        issues.append("missing usage or unexpected model")
    if not events or events[-1]["type"] != "turn.completed":
        issues.append("turn did not complete")
    # A spawn may emit more than one completed event for the same child.
    children = {
        child
        for e in events
        if e.get("type") == "item.completed"
        and e.get("item", {}).get("tool") == "spawn_agent"
        for child in e["item"]["receiver_thread_ids"]
    }
    if len(children) != 1:
        issues.append("expected exactly one spawned agent")
    if any(e.get("item", {}).get("type") == "command_execution" for e in events):
        issues.append("unexpected command execution")
    if None in search_ms:
        issues.append("missing search result-ready timing")
    names = [name for name, _ in handlers]
    if names.count("new_context") != int(case in ("reset", "seed")):
        issues.append("unexpected reset count")
    if case != "seed":
        try:
            result["pages_sha256"] = score(
                home, case, messages, offsets, searches, names
            )
        except (ValueError, KeyError, TypeError) as err:
            issues.append(f"tool verification: {err}")
    if problem:
        result["grade"] = score_problem(case, reply)
        if issues:
            result["grade"] = {"correct": 0, "status": "incomplete run"}
    else:
        expected = {
            "seed": "READY",
            "dense": "FOUND",
            "pages": "PAGED",
            "reset": "RECOVERED",
        }
        if not reply or reply.strip() != expected[case]:
            issues.append("wrong final reply")
        if case == "reset" and "recalllist_windows" not in names:
            issues.append("no history window list")
    result["issues"] = issues
    result["passed"] = not issues and (not problem or bool(result["grade"]["correct"]))
    (arm / "result.json").write_text(json.dumps(result, indent=2))
    print(result, flush=True)
    if issues:
        raise RuntimeError(f"{case}: {'; '.join(issues)}; evidence in {arm}")


def tool_timings(log):
    # A ready result may wait for the sampling loop before the handler logs completion.
    ready = {
        call: float(ms)
        for ms, call in re.findall(
            r'dispatch_to_result_ready_ms=([0-9.]+) .*?call_id="([^"]+)"', log
        )
    }
    handlers = []
    searches = {}
    for name, call, ms in re.findall(
        r"tool_name=(recall\w+|new_context) call_id=(\S+) .*?handler_duration_ms=(\d+)",
        log,
    ):
        handlers.append((name, ms))
        if name == "recallsearch_contents":
            searches[call] = ready.get(call)
    return handlers, searches


def kill(proc):
    if hasattr(os, "killpg"):
        os.killpg(proc.pid, signal.SIGKILL)
    else:
        proc.kill()


def measure(proc, home, offsets, wall_limit, response_limit):
    records = {}
    stopped = None
    usage = None
    start = time.monotonic()
    try:
        while True:
            if hasattr(os, "wait4"):
                pid, status, usage = os.wait4(proc.pid, os.WNOHANG)
                if pid:
                    proc.returncode = os.waitstatus_to_exitcode(status)
                    break
            elif proc.poll() is not None:
                break
            poll_usage(home, offsets, records)
            now = time.monotonic()
            if stopped is None:
                if now - start >= wall_limit:
                    stopped = "time limit"
                elif len(records) >= response_limit:
                    stopped = "observed response limit"
                if stopped is not None:
                    if hasattr(os, "killpg"):
                        os.killpg(proc.pid, signal.SIGTERM)
                    else:
                        proc.terminate()
                    kill_at = now + 5
            elif now >= kill_at:
                kill(proc)
            time.sleep(0.1)
    except BaseException:
        with suppress(ProcessLookupError):
            kill(proc)
        raise
    elapsed = time.monotonic() - start
    poll_usage(home, offsets, records)
    if len(records) > response_limit and stopped is None:
        stopped = "observed response limit exceeded at exit"
    if usage is None:
        return records, stopped, {"seconds": round(elapsed, 3)}
    return (
        records,
        stopped,
        {
            "seconds": round(elapsed, 3),
            "user_cpu_seconds": usage.ru_utime,
            "system_cpu_seconds": usage.ru_stime,
            "peak_single_process_rss_bytes": usage.ru_maxrss
            * (1 if sys.platform == "darwin" else 1024),
            "block_input_ops": usage.ru_inblock,
            "block_output_ops": usage.ru_oublock,
        },
    )


def main():
    os.umask(0o077)
    if sys.argv[1:2] == ["fixture"]:
        parser = argparse.ArgumentParser(
            description="Extend the same seed without inference."
        )
        parser.add_argument("directory", type=Path)
        parser.add_argument("--messages", type=int, choices=WALL_LIMITS, required=True)
        args = parser.parse_args(sys.argv[2:])
        make_fixture(args.directory.absolute(), args.messages)
        return

    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--live", action="store_true", required=True)
    parser.add_argument("binary", type=Path)
    parser.add_argument("directory", type=Path)
    parser.add_argument("label")
    parser.add_argument("--messages", type=int, choices=WALL_LIMITS, default=6000)
    parser.add_argument("--case", choices=(*CASES, *PROBLEMS, "problems"))
    args = parser.parse_args()
    directory = args.directory.absolute()
    binary = args.binary.resolve(strict=True)
    if args.label == "seed":
        if args.case:
            parser.error("Seed runs do not take --case")
        directory.mkdir()
        cases = {"seed": SEED}
    elif not re.fullmatch("[a-zA-Z0-9_-]+", args.label):
        parser.error("Use a new label per build/size pair")
    elif not fixture_path(directory, args.messages).is_dir():
        parser.error("Build this size first with the offline fixture command")
    elif args.case in (*PROBLEMS, "problems"):
        cases = {
            case: problem_prompt(case)
            for case in PROBLEMS
            if args.case in ("problems", case)
        }
    else:
        cases = {
            case: RULES + prompt
            for case, prompt in CASES.items()
            if not args.case or args.case == case
        }
    if not directory.is_dir() or directory.stat().st_mode & 0o077:
        parser.error("Use a private directory created by the seed run")
    result = directory / args.label
    result.mkdir()
    for case, prompt in cases.items():
        arm = result / case
        arm.mkdir()
        run(binary, directory, arm, case, prompt, args.messages)
        if case == "seed":
            make_fixture(directory, args.messages)


if __name__ == "__main__":
    main()
