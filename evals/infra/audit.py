"""Keep selected SEN event fields in private Harbor agent logs."""

import hashlib
import json
import mmap
import os
import re
from datetime import UTC, datetime

from steps import (
    SHELL_DENIED,
    collect_trace,
    command_kind,
    error_diagnostic,
    events,
    record_diagnostic,
    token_usage,
)

MAX_SOURCE_BYTES = 16 * 1024 * 1024
MAX_TEXT_BYTES = 8192
CREDENTIAL_EXPRESSION = re.compile(
    r"\b(?:[\w-]+[_-])?(?:authorization|api[-_ ]?key|cookie|password|passwd|"
    r"secret(?:[-_ ]?key)?|token|credentials?)[\"']?\s*[:=]|"
    r"--(?:api[-_]?key|token|password|secret|cookie)\b",
    re.IGNORECASE,
)
TOKEN_TEXT = re.compile(
    r"\b(?:bearer|basic)\s+[\w.+/=-]{8,}|"
    r"\b(?:sk[-_]|gh[pousr]_|github_pat_|hf_|xox[baprs]-|ya29\.|AKIA|AIza)[\w.+/=-]+|"
    r"\beyJ[\w-]+(?:\.[\w-]+){2}\b|\b[A-Za-z0-9_-]{32,}\b",
    re.IGNORECASE,
)
URL_SECRET = re.compile(r"(https?://)[^/\s\"']+@|([?&][^=&\s\"']+=)[^&\s\"']+")
TOOLS = (
    "apply_patch",
    "exec",
    "exec_command",
    "list_dir",
    "read_file",
    "send_message",
    "sleep",
    "spawn_agent",
    "tool_search",
    "update_plan",
    "view_image",
    "wait",
    "wait_agent",
    "web_search",
    "write_stdin",
)
CLI_ITEMS = (
    "agent_message",
    "collab_tool_call",
    "command_execution",
    "error",
    "file_change",
    "mcp_tool_call",
    "reasoning",
    "todo_list",
    "tool_call",
    "web_search",
)
TOOL_EVENTS = (
    "custom_tool_call",
    "custom_tool_call_output",
    "function_call",
    "function_call_output",
)


def scrub_payloads(directory, secrets):
    """Discard text or opaque artifacts that still contain credentials."""
    secrets = [value.encode() for value in secrets]
    discarded = False
    for path in directory.rglob("*"):
        if path.is_symlink() or not path.is_file() or not path.stat().st_size:
            continue
        with (
            path.open("rb") as source,
            mmap.mmap(source.fileno(), 0, access=mmap.ACCESS_READ) as data,
        ):
            if any(data.find(secret) != -1 for secret in secrets):
                path.unlink()
                discarded = True
    if discarded:
        raise RuntimeError("Credential in trial payload; discarded affected files")


async def stream_events(environment, agent, command, meta):
    """Write sanitized CLI events on the host as they arrive, including before cancellation."""
    state = meta["audit"]["events"] = {"records": 0, "malformed": 0}
    key = os.urandom(32)
    meta["turns"] = 0
    with (agent.logs_dir / "sen-events.jsonl").open("x", buffering=1) as log:

        async def receive(line, _stream):
            timestamp = datetime.now(UTC).isoformat()
            try:
                row = json.loads(line)
                if not isinstance(row, dict):
                    raise TypeError("Expected an event")
                evidence = cli_event(row, key, agent.secrets)
                summary = events([row], timestamp=timestamp)
            except (TypeError, ValueError, RecursionError):
                state["malformed"] += 1
                return
            meta["turns"] += summary.pop("turns")
            if diagnostic := next(iter(summary.pop("diagnostics", ())), None):
                record_diagnostic(meta, diagnostic)
            summary.pop("permissions", None)
            meta.update(summary)
            if evidence:
                evidence["timestamp"] = timestamp
                if diagnostic:
                    evidence.update(diagnostic)
                print(json.dumps(evidence), file=log)
                state["records"] += 1
                if (
                    evidence.get("item") == "tool_call"
                    and evidence["event"] == "item.started"
                ):
                    state["calls"] = state.get("calls", 0) + 1

        return await environment.run_sen(command, agent, receive)


async def collect_audit(environment, agent, summary):
    state = summary["audit"]
    if thread := summary.get("thread"):
        find = f"find /tmp/sen/home/sessions -type f -name 'rollout-*-{thread}.jsonl'"
        rollout = await environment.exec(
            find + f" -exec head -c {MAX_SOURCE_BYTES + 1} {{}} \\; -quit"
        )
        rows, state["tools"] = save_projection(
            agent.logs_dir / "sen-tools.jsonl", rollout, agent.secrets
        )
        try:
            collect_trace(summary, rows)
        except (AttributeError, KeyError, TypeError, ValueError) as exc:
            summary["trace_error"] = type(exc).__name__
        if state["tools"]["limited"] and "usage" not in summary:
            tail = await environment.exec(
                find + f" -exec tail -c {MAX_SOURCE_BYTES} {{}} \\; -quit"
            )
            for row in tail_records(tail):
                payload = row.get("payload")
                if (
                    row.get("type") == "token_usage_record"
                    and isinstance(payload, dict)
                    and (usage := token_usage(payload.get("turn_token_usage")))
                ):
                    summary["partial_usage"] = usage
    else:
        state["tools"] = {"missing_thread": True}


async def collect_stderr(environment, meta):
    result = await environment.exec("tail -c 65536 /tmp/sen/stderr")
    if result.return_code:
        return
    timestamp = datetime.now(UTC).isoformat()
    for line in (result.stdout or "").splitlines():
        diagnostic = error_diagnostic(line)
        if SHELL_DENIED.search(line):
            diagnostic = {"classification": "permission", "permission": "shell"}
        elif line.startswith("Codex cannot access session files at ") and (
            " (permission denied)." in line
        ):
            diagnostic = {"classification": "permission", "permission": "file"}
        if diagnostic["classification"] not in ("unknown", "rerouted"):
            record_diagnostic(
                meta,
                {
                    "event": "stderr",
                    "timestamp": timestamp,
                    "timestamp_source": "collection",
                    **diagnostic,
                },
            )


def tail_records(result):
    if not result.return_code:
        for line in (result.stdout or "").split("\n")[1:-1]:
            try:
                row = json.loads(line)
            except (TypeError, ValueError, RecursionError):
                continue
            if isinstance(row, dict):
                yield row


def save_projection(path, result, secrets):
    key = os.urandom(32)
    raw = (result.stdout or "").encode("utf-8") if not result.return_code else b""
    lines = raw[:MAX_SOURCE_BYTES].split(b"\n")
    state = {
        "read_error": bool(result.return_code),
        "limited": len(raw) > MAX_SOURCE_BYTES,
        "truncated": len(raw) > MAX_SOURCE_BYTES or bool(lines[-1]),
        "malformed": 0,
        "records": 0,
    }
    rows = []
    with os.fdopen(
        os.open(path, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600), "w"
    ) as f:
        f.write(json.dumps({"schema": 1, "source": "rollout"}) + "\n")
        for line in lines[:-1]:
            try:
                row = json.loads(line)
                if not isinstance(row, dict):
                    raise TypeError("Not a JSON object")
                evidence = tool_event(row, key, secrets)
            except (TypeError, ValueError, RecursionError):
                state["malformed"] += 1
                continue
            rows.append(row)
            if evidence:
                f.write(json.dumps(evidence) + "\n")
                state["records"] += 1
                if evidence["event"] in ("function_call", "custom_tool_call"):
                    state["calls"] = state.get("calls", 0) + 1
        f.write(json.dumps({"capture": state}) + "\n")
    return rows, state


def fingerprint(value, key):
    if isinstance(value, str):
        # A fresh key links records within an attempt without exposing reusable guesses.
        raw = value.encode("utf-8", errors="surrogatepass")
        return hashlib.blake2b(raw, key=key, digest_size=16).hexdigest()
    return None


def sanitized_text(value, secrets):
    if not isinstance(value, str):
        return None
    for secret in secrets:
        value = value.replace(secret, "[redacted]")
    if CREDENTIAL_EXPRESSION.search(value):
        return "[redacted: credential expression]"
    value = URL_SECRET.sub(lambda match: (match[1] or match[2]) + "[redacted]", value)
    value = TOKEN_TEXT.sub("[redacted]", value)
    raw = value.encode("utf-8", errors="replace")
    if len(raw) > MAX_TEXT_BYTES:
        return raw[: MAX_TEXT_BYTES - 3].decode("utf-8", errors="ignore") + "…"
    return value


def cli_event(row, key, secrets):
    kind = row.get("type")
    if kind in ("thread.started", "turn.started", "turn.failed", "error"):
        return {"event": kind}
    if kind == "turn.completed":
        return {"event": kind, "usage": token_usage(row.get("usage"))}
    if kind not in ("item.started", "item.updated", "item.completed"):
        return None
    item = row.get("item")
    if not isinstance(item, dict):
        return None
    item_type = item.get("type")
    event = {
        "event": kind,
        "item": item_type if item_type in CLI_ITEMS else "unknown",
        "id": fingerprint(item.get("id"), key),
    }
    if item_type in ("tool_call", "mcp_tool_call", "collab_tool_call"):
        name = item.get("tool")
        event["tool"] = name if name in TOOLS else "other"
    if item_type == "command_execution":
        command = item.get("command")
        if isinstance(command, str):
            event["command"] = sanitized_text(command, secrets)
            event["activity"] = command_kind(command)
        exit_code = item.get("exit_code")
        if type(exit_code) is int and -(2**31) <= exit_code < 2**31:
            event["exit_code"] = exit_code
    if item_type == "agent_message":
        event["text_fingerprint"] = fingerprint(item.get("text"), key)
    return event


def tool_event(row, key, secrets):
    item = row.get("payload")
    if row.get("type") != "response_item" or not isinstance(item, dict):
        return None
    kind = item.get("type")
    if kind not in TOOL_EVENTS:
        return None
    call = {"event": kind, "id": fingerprint(item.get("call_id"), key)}
    if kind in ("custom_tool_call", "function_call"):
        name = item.get("name")
        call["tool"] = name if name in TOOLS else "other"
        args = item.get("arguments", item.get("input"))
        call["args_fingerprint"] = fingerprint(args, key)
        if name in TOOLS:
            call["arguments"] = sanitized_text(args, secrets)
    return call
