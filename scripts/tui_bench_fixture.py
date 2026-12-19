"""Deterministic synthetic SEN rollouts; no personal history or provider calls."""

import hashlib
import json
from datetime import datetime, timedelta, timezone
from itertools import count
from uuid import NAMESPACE_URL, uuid5

MAIN_MARKER = b"BENCHMAIN"
SIDE_MARKERS = tuple(f"BENCHSIDE{i}".encode() for i in range(1, 4))


def mixed_output(seed, size):
    lines = []
    remaining = size
    i = 0
    while remaining > 0:
        digest = hashlib.sha256(f"{seed}:{i}".encode()).hexdigest()
        component = ("index", "worker", "store", "parser", "cache", "scheduler")[i % 6]
        count = int(digest[:6], 16)
        ref, checksum = digest[:16], digest[16:]
        line = (
            (
                f"14:{i % 60:02d}:{count % 60:02d} INFO {component}: loaded shard {count} "
                f"from /var/cache/sen/{ref}.json checksum={checksum}\n"
            ),
            f'{{"component":"{component}","elapsed_us":{count},"revision":"{digest}"}}\n',
            f'const {component}_{i}: &str = "{digest}"; // generated revision\n',
            f"/tmp/sen-build/{component}/{ref}/out/lib{component}-{checksum}.rlib\n",
        )[i % 4]
        lines.append(line[:remaining])
        remaining -= len(line)
        i += 1
    return "".join(lines)


def seed_rollout(
    home, workspace, index, turns, output_bytes, parent=None, *, include_file_change
):
    """Write self-contained paginated rollouts using the durable SEN event shape."""
    thread_id = str(uuid5(NAMESPACE_URL, f"sen-tui-bench:{index}"))
    items = count()

    def item_id():
        return str(uuid5(NAMESPACE_URL, f"{thread_id}:{next(items)}"))

    clock = datetime.now(timezone.utc) - timedelta(minutes=5 - index)
    stamp = clock.isoformat(timespec="milliseconds")
    start_ms = int(clock.timestamp() * 1000)
    day = home / "sessions" / clock.strftime("%Y/%m/%d")
    day.mkdir(parents=True, exist_ok=True)
    route = day / f"rollout-{clock:%Y-%m-%dT%H-%M-%S}-{thread_id}.jsonl"
    marker = MAIN_MARKER.decode() if not index else SIDE_MARKERS[index - 1].decode()
    meta = {
        "id": thread_id,
        "session_id": parent or thread_id,
        "timestamp": stamp,
        "cwd": str(workspace),
        "originator": "codex-tui",
        "cli_version": "0.0.0",
        "source": "cli",
        "model_provider": "openai",
        "history_mode": "paginated",
        "runtime_workspace_roots": [str(workspace)],
        "thread_source": "user" if parent is None else "tui_side_chat",
    }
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
                    {
                        "timestamp": stamp,
                        "ordinal": ordinal,
                        "type": kind,
                        "payload": payload,
                    }
                )
                + "\n"
            )
            ordinal += 1

        def message(role, text, item_id):
            record(
                "response_item",
                {
                    "type": "message",
                    "id": item_id,
                    "role": role,
                    "content": [
                        {
                            "type": "output_text"
                            if role == "assistant"
                            else "input_text",
                            "text": text,
                        }
                    ],
                },
            )

        def event(kind, **fields):
            record("event_msg", dict(type=kind, **fields))

        def completed(kind, ident, **fields):
            event(
                "item_completed",
                thread_id=thread_id,
                turn_id=turn_id,
                item=dict(type=kind, id=ident, **fields),
                started_at_ms=start_ms,
                completed_at_ms=start_ms + 25,
            )

        record("session_meta", meta)
        if parent:
            message(
                "developer",
                "<side_conversation>\nThis is a side chat.\n</side_conversation>",
                item_id(),
            )
            message(
                "user",
                "Side conversation boundary.\n\nInherited context is reference only.",
                item_id(),
            )
        for turn in range(turns):
            turn_id, user_id, agent_id = (item_id() for _ in range(3))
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
                content=[{"type": "text", "text": prompt}],
                text_elements=[],
            )
            for call in range(50):
                command = f"printf sample-{index}-{turn}-{call}"
                output = mixed_output(f"{index}:{turn}:{call}", output_bytes)
                assert len(output.encode("ascii")) == output_bytes
                completed(
                    "CommandExecution",
                    f"exec-{item_id()}",
                    process_id=str(10000 + call),
                    command=["/bin/bash", "-lc", command],
                    cwd=workspace.as_uri(),
                    parsed_cmd=[{"type": "unknown", "cmd": command}],
                    source="unified_exec_startup",
                    status="completed",
                    aggregated_output=output,
                    exit_code=0,
                    duration={"secs": 0, "nanos": 25_000_000},
                )
            if include_file_change:
                completed(
                    "FileChange",
                    item_id(),
                    status="completed",
                    changes={
                        str(workspace / "bench.txt"): {
                            "type": "update",
                            "unified_diff": "@@ -1 +1 @@\n-old\n+new\n",
                        }
                    },
                )
            message("assistant", answer, agent_id)
            completed(
                "AgentMessage", agent_id, content=[{"type": "Text", "text": answer}]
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


def prepare_case(case, workload, sides, output_bytes):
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
log_dir = {json.dumps(str(case / "logs"))}
approval_policy = "never"
sandbox_mode = "workspace-write"
[projects.{json.dumps(str(workspace))}]
trust_level = "trusted"
[features]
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
close_sidebar_tab = ["f6"]
""",
        encoding="utf-8",
    )
    if workload == "startup":
        return []
    # Keep Main identical as sides are added so the slope measures added chats.
    main_turns, side_turns = 24, 12
    # Keep F4's latest activity on the command group in typing cases. The
    # Markdown diff remains in every fixture, alongside the synthetic edit elsewhere.
    include_file_change = workload != "typing"
    thread_id = seed_rollout(
        home,
        workspace,
        0,
        main_turns,
        output_bytes,
        include_file_change=include_file_change,
    )
    return [thread_id] + [
        seed_rollout(
            home,
            workspace,
            index,
            side_turns,
            output_bytes,
            thread_id,
            include_file_change=include_file_change,
        )
        for index in range(1, sides + 1)
    ]
