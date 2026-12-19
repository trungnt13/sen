"""Opt-in paid Memento benchmark. Run with --live BINARY PRIVATE_DIR seed, then a label per build.

Each arm resumes a fresh copy of the same real two-agent session, extended offline
with deterministic long history. Keep PRIVATE_DIR outside the checkout. Requires
OPENAI_API_KEY and zstd. Inspect tool arguments, results and usage in each arm.
"""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import time

from score import score

CONFIG = """
diagnostic_log_capture = true
model_context_window = 100000
model = "gpt-6-luna"
model_reasoning_effort = "low"
model_provider = "benchmark"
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
Use agents via Code Mode; memo, recall, new_context only as direct tools.
Spawn exactly one fresh agent with fork_turns none, inherit this model, and wait for completion.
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
"Do not reset again. Directly call recall.search_contents for ledger- on self, role assistant,
limit 1. If found reply only RECOVERED." Call new_context once, then follow that checkpoint.""",
}


def extend(home):
    paths = list((home / "sessions").rglob("*.jsonl"))
    if len(paths) != 2:
        raise ValueError("Expected root and archive")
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
        history = []
        for i in range(6000):
            body = (
                f"ledger-{i:05d} "
                + ("quartz " + hashlib.sha256(str(i).encode()).hexdigest()) * 14
            )
            history.append(
                dict(
                    timestamp=rows[at - 1]["timestamp"],
                    type="response_item",
                    payload=dict(
                        type="message",
                        role="assistant",
                        content=[dict(type="output_text", text=body)],
                    ),
                )
            )
        rows[at:at] = history
        with path.open("w") as out:
            for i, row in enumerate(rows):
                row["ordinal"] = i
                print(json.dumps(row, separators=(",", ":")), file=out)
        if not root:
            subprocess.run(["zstd", "-q", "--rm", path], check=True)
    for path in home.glob("asm_thread_history_2.sqlite*"):
        path.unlink()


def usage(home):
    records = {}
    for path in (home / "sessions").rglob("*.jsonl"):
        with path.open("rb") as stream:
            for line in stream:
                if b'"token_usage_record"' in line and line.endswith(b"\n"):
                    row = json.loads(line)
                    if row["type"] == "token_usage_record":
                        r = row["payload"]
                        records[r["response_id"]] = (r["model"], r["usage"])
    return records


def run(binary, directory, arm, case, prompt):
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
        shutil.copytree(directory / "fixture", home, symlinks=True)
        cmd.append("resume")
    cmd.extend(
        [
            "--dangerously-bypass-approvals-and-sandbox",
            "--skip-git-repo-check",
            "--json",
        ]
    )
    if case != "seed":
        cmd.append((home / "root").read_text())
    cmd.append("-")
    env = {k: os.environ[k] for k in ("PATH", "USER", "HOME", "OPENAI_API_KEY")}
    env.update(CODEX_HOME=str(home), RUST_LOG="codex_core::tools::parallel=info")
    before = usage(home)
    (arm / "prompt").write_text(prompt)
    stopped = None
    start = time.monotonic()
    with (
        (arm / "events").open("xb") as out,
        (arm / "log").open("xb") as err,
        (arm / "prompt").open() as inp,
    ):
        with subprocess.Popen(
            cmd, cwd=work, env=env, stdin=inp, stdout=out, stderr=err
        ) as proc:
            try:
                while proc.poll() is None:
                    if time.monotonic() - start > 120:
                        stopped = "time limit"
                        break
                    if len(usage(home).keys() - before.keys()) >= 16:
                        stopped = "response limit"
                        break
                    time.sleep(0.2)
            finally:
                if proc.poll() is None:
                    proc.terminate()
    elapsed = time.monotonic() - start
    records = {k: v for k, v in usage(home).items() if k not in before}
    (arm / "usage.json").write_text(json.dumps(records))
    timings = re.findall(
        r"tool_name=(recall\w+|new_context) .*?handler_duration_ms=(\d+)",
        (arm / "log").read_text(),
    )
    result = dict(
        case=case,
        seconds=round(elapsed, 3),
        responses=len(records),
        handlers_ms=timings,
    )
    home.rename(arm / "home")
    if stopped:
        raise RuntimeError(f"{case}: {stopped} reached; evidence in {arm}")
    events = [json.loads(line) for line in (arm / "events").read_text().splitlines()]
    replies = [
        e["item"]["text"]
        for e in events
        if e.get("item", {}).get("type") == "agent_message"
    ]
    expected = {
        "seed": "READY",
        "dense": "FOUND",
        "pages": "PAGED",
        "reset": "RECOVERED",
    }
    names = [name for name, _ in timings]
    if (
        proc.returncode
        or not records
        or any(model != "gpt-6-luna" for model, _ in records.values())
        or not replies
        or replies[-1].strip() != expected[case]
        or events[-1]["type"] != "turn.completed"
        or not any(e.get("item", {}).get("tool") == "spawn_agent" for e in events)
        or names.count("new_context") != int(case in ("reset", "seed"))
        or (
            case != "seed"
            and names.count("recallsearch_contents") != (3 if case == "pages" else 1)
        )
        or (case == "reset" and "recalllist_windows" not in names)
    ):
        raise RuntimeError(arm)
    if case == "seed":
        extend(shutil.copytree(arm / "home", directory / "fixture", symlinks=True))
    else:
        result["pages_sha256"] = score(arm / "home", case)
    (arm / "result.json").write_text(json.dumps(result))
    print(result, flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--live", action="store_true", required=True)
    parser.add_argument("binary", type=Path)
    parser.add_argument("directory", type=Path)
    parser.add_argument("label")
    parser.add_argument("--case", choices=CASES)
    args = parser.parse_args()
    os.umask(0o077)
    directory = args.directory.absolute()
    if args.label == "seed":
        if args.case:
            parser.error("Seed runs do not take --case")
        directory.mkdir()
    elif not re.fullmatch("[a-zA-Z0-9_-]+", args.label):
        parser.error("Use a new label per build")
    if not directory.is_dir() or directory.stat().st_mode & 0o077:
        parser.error("Use a private directory created by the seed run")
    result = directory / args.label
    result.mkdir()
    cases = (
        {"seed": SEED}
        if args.label == "seed"
        else {k: RULES + v for k, v in CASES.items()}
    )
    for case, prompt in cases.items():
        if args.case and args.case != case:
            continue
        arm = result / case
        arm.mkdir()
        run(args.binary.resolve(strict=True), directory, arm, case, prompt)


if __name__ == "__main__":
    main()
