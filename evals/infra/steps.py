"""Summarize the root rollout inside the trial. Stdlib only; export no content."""

import json
import re
from collections import Counter
from datetime import UTC, datetime
from pathlib import Path
from uuid import UUID

EFFORTS = ["none", "minimal", "low", "medium", "high", "xhigh", "max"]
ACTIVITIES = (
    "explore",
    "read",
    "reason",
    "edit",
    "execute",
    "verify",
    "wait",
    "coordinate",
    "communicate",
    "mixed",
    "unknown",
)
FLAGS = (
    "empty_wait",
    "poll_loop",
    "duplicate_read",
    "duplicate_call",
    "failed_tool",
    "invalid_call",
    "retry_loop",
    "output_bloat",
)
TOKEN_FIELDS = (
    "input_tokens",
    "cached_input_tokens",
    "cache_write_input_tokens",
    "output_tokens",
    "reasoning_output_tokens",
    "total_tokens",
)
FILE_DENIED = re.compile(
    r"^(?:(?:PermissionError|OSError): \[Errno (?:1|13|30)\] "
    r"(?:Permission denied|Operation not permitted|Read-only file system): ['\"]"
    r"|(?:(?:cat|chmod|chown|cp|find|head|ln|ls|mkdir|mv|rm|sed|tail|tee|touch): [^\n]+: "
    r"|(?:[\w/.-]*sh): [^\n]+: (?=Read-only file system))"
    r"(?:Permission denied|Operation not permitted|Read-only file system)\s*$)",
    re.IGNORECASE | re.MULTILINE,
)
SHELL_DENIED = re.compile(
    r"^(?:(?:[\w/.-]*sh|timeout): [^\n]+: Permission denied\s*$"
    r"|exec command rejected by user\s*$"
    r"|approval policy is [\w:]+; reject command\b"
    r"|approval required by policy(?: rule)?, but AskForApproval\b"
    r"|`[^\n]+` rejected: blocked by policy\s*$)",
    re.IGNORECASE | re.MULTILINE,
)
PATCH_DENIED = re.compile(
    r"^(?:patch rejected by user\s*$|writing (?:outside of the project|"
    r"is blocked by read-only sandbox); rejected by user approval settings\b"
    r"|(?:error: )?failed to (?:read|write|delete|create) [^\n]+(?:: |\n *)"
    r"(?:Permission denied|Operation not permitted|Read-only file system) \(os error (?:1|13|30)\))",
    re.IGNORECASE | re.MULTILINE,
)
PROVIDER_HTTP = re.compile(
    r"(?:\bunexpected status(?: code)? |\bHTTP(?:/\d(?:\.\d)?)? )([45]\d{2})\b",
    re.IGNORECASE,
)
GUARDRAIL = re.compile(
    r"^The input was rejected by the content policy\.|"
    r"^This (?:request has been|content was) flagged for possible (?:cybersecurity|biological) risk\.|"
    r"^This request was blocked due to a misalignment policy violation\.|"
    r"^Your workspace inference hook blocked this request\.|"
    r"\bincomplete response returned, reason: content_filter\b|"
    r'"code"\s*:\s*"(?:content_policy_violation|cyber_policy|bio_policy|'
    r'misalignment_policy_violation|inference_hook_denied)"',
    re.IGNORECASE,
)


def records(path):
    with path.open("rb") as stream:
        for line in stream:
            if not line.endswith(b"\n"):  # Deadline interrupted an append.
                break
            yield json.loads(line)


def token_usage(value):
    if not isinstance(value, dict):
        return {}
    return {
        key: n
        for key in TOKEN_FIELDS
        if type(n := value.get(key)) is int and 0 <= n < 2**53
    }


def command_kind(command):
    if re.search(
        r"\b(pytest|unittest|cargo test|just test|go test|npm test|ruff check|ctest|make test)\b",
        command,
    ):
        return "verify"
    if re.match(r"(sleep|wait)\b", command):
        return "wait"
    if re.match(r"(apply_patch|sed -i|tee|touch|mv|cp|rm)\b", command) or re.search(
        r"\s>>?\s*\w", command
    ):
        return "edit"
    if re.match(r"(cat|head|tail|less|sed -n|git show)\b", command):
        return "read"
    if re.match(r"(rg|ls|find|grep|git (status|diff|log|grep))\b", command):
        return "explore"
    return "execute"


def activities(name, args, commands):
    if name == "exec":
        # A Code Mode cell is one model call, not one call per nested command.
        names = set(re.findall(r"\btools\.(\w+)\s*\(", args))
        if not names:
            return {"execute"}
    else:
        names = {name}
    kinds = set()
    for tool in names:
        if tool == "exec_command":
            if commands:
                kinds.update(commands)
            else:
                cmd = re.search(r"""["']?cmd["']?\s*:\s*["'\x60]([^"'\x60]+)""", args)
                kinds.add(command_kind(cmd[1]) if cmd else "execute")
        elif tool in ("wait", "sleep", "wait_agent", "write_stdin"):
            kinds.add(
                "execute"
                if tool == "write_stdin"
                and re.search(r"""["']?chars["']?\s*:\s*["'][^"']""", args)
                else "wait"
            )
        elif tool == "apply_patch":
            kinds.add("edit")
        elif "agent" in tool or tool in ("send_message", "post"):
            kinds.add("coordinate")
        elif tool in ("view_image", "read_file"):
            kinds.add("read")
        elif tool in ("tool_search", "web_search", "list_dir"):
            kinds.add("explore")
        elif tool == "update_plan":
            kinds.add("reason")
        else:
            kinds.add("unknown")
    return kinds


def result_info(output, waiting):
    """Remove only known transport headers; a completed silent job is not a quiet poll."""
    if isinstance(output, list):
        output = "\n".join(p.get("text", "<media>") for p in output)
    header, sep, body = output.partition("\nOutput:\n")
    if not sep or not header.startswith(("Script ", "Chunk ID:", "Wall time:")):
        header, body = "", output
    body = body.removeprefix("\n") if sep else body
    if waiting and body.startswith("Your wait call returned.\n"):
        body = ""
    running = re.search(
        r"running with (cell|session) ID (\S+)",
        header.split("\n", 4)[0] if header.startswith("Script") else header,
    )
    exit_code = re.search(r"Process exited with code (-?\d+)", header)
    failed = header.startswith(("Script failed", "Script terminated")) or bool(
        exit_code and exit_code[1] != "0"
    )
    poll = None
    if (
        waiting
        and running
        and not body
        and not re.search(r"Original token count: [1-9]", header)
    ):
        poll = running[0]
    # Code Mode can forward the structured UnifiedExec response as text.
    if header.startswith("Script completed") and body.startswith("{"):
        try:
            data = json.loads(body)
        except ValueError:
            data = {}
        if "chunk_id" in data and "wall_time_seconds" in data and "output" in data:
            failed = bool(data.get("exit_code"))
            if (
                waiting
                and data.get("session_id")
                and data.get("output") == ""
                and not data.get("original_token_count")
            ):
                poll = str(data["session_id"])
            body = json.dumps(
                {
                    k: v
                    for k, v in data.items()
                    if k not in ("chunk_id", "wall_time_seconds", "wait_reminder")
                },
                sort_keys=True,
            )
    flags = set()
    if (
        not header
        and body.startswith(
            (
                "unsupported call:",
                "unsupported custom tool call:",
                "failed to parse function arguments:",
                "invalid arguments",
            )
        )
        or (
            header.startswith("Script failed")
            and re.search(
                r"required (when|field)|missing field|not a function|SyntaxError", body
            )
        )
    ):
        flags.add("invalid_call")
        failed = True
    if failed or (
        not header
        and body.startswith(
            (
                "failed to run",
                "apply_patch verification failed",
                "write_stdin failed:",
                "exec_command failed:",
            )
        )
    ):
        flags.add("failed_tool")
    if len(output.encode()) >= 16384 or re.search(
        r"Warning: truncated output|\b\d+ (tokens|bytes|chars|characters) truncated",
        output,
    ):
        flags.add("output_bloat")
    stable = re.sub(r"(?m)^(Chunk ID:|Wall time).*", "", header)
    return flags, poll, hash((stable, body))


def trace(rows, meta):
    steps = []
    effort_changes = []
    calls = {}
    batch = []
    fallback = "unknown"
    window = peak = None
    usage = Counter()
    seen = set()
    totals = Counter()
    prior = {}
    for row in rows:
        if row["type"] == "turn_context":
            effort = row["payload"].get("effort")
        elif (
            row["type"] == "response_item"
            and row["payload"].get("type") == "configuration_update"
            and (row.get("metadata") or {}).get("harness_authored_configuration")
            is True
        ):
            effort = row["payload"]["reasoning"]["effort"]
        else:
            effort = None
        if effort in EFFORTS:
            effort_changes.append([len(steps), row["type"], effort])
        if row["type"] not in ("response_item", "token_usage_record", "event_msg"):
            continue
        p = row["payload"]
        kind = p.get("type")
        if row["type"] == "event_msg":
            if kind == "patch_apply_end" and p.get("success") is False:
                record_patch_denial(meta, row, p.get("stderr"))
            if kind == "task_started":
                window = p.get("model_context_window")
            if kind == "token_count" and p.get("info"):
                window = p["info"].get("model_context_window") or window
                # Older binaries only emit cumulative counts. Never count them as steps.
                total = token_usage(p["info"]["total_token_usage"])
                for key, n in total.items():
                    totals[key] += max(0, n - prior.get(key, 0))
                prior = total
            if kind == "item_completed" and p["item"]["type"] == "FileChange":
                item = p["item"]
                if item.get("status") in ("failed", "declined"):
                    record_patch_denial(meta, row, item.get("stderr"))
            if kind == "item_completed" and p["item"]["type"] == "CommandExecution":
                item = p["item"]
                # Attribute nested completions only within one open invocation.
                if len(calls) == 1:
                    call = next(iter(calls.values()))
                    # A background job can finish during an unrelated call.
                    if (
                        not item.get("command")
                        or item["command"][-1] not in call["args"]
                    ):
                        continue
                    for cmd in item.get("parsed_cmd", []):
                        label = {
                            "list_files": "explore",
                            "search": "explore",
                            "read": "read",
                        }.get(cmd["type"])
                        call["commands"].add(label or command_kind(cmd["cmd"]))
                    call["nonzero"] |= bool(item.get("exit_code"))
            continue
        if row["type"] == "response_item":
            if kind in ("function_call", "custom_tool_call"):
                call = {
                    "name": p["name"],
                    "args": p.get("arguments", p.get("input", "")),
                    "commands": set(),
                    "nonzero": False,
                }
                calls[p["call_id"]] = call
                batch.append(call)
            elif kind in ("function_call_output", "custom_tool_call_output"):
                # notify() injects an extra named output under the cell's call ID.
                if kind == "custom_tool_call_output" and p.get("name") == "exec":
                    continue
                if (call := calls.pop(p.get("call_id"), None)) is not None:
                    name, args = call["name"], call["args"]
                    waiting = name in ("wait", "write_stdin") or (
                        name == "exec" and "tools.write_stdin" in args
                    )
                    if waiting:
                        waiting = activities(name, args, call["commands"]) == {"wait"}
                    call["result"] = result_info(p["output"], waiting)
            elif kind == "reasoning" and fallback == "unknown":
                fallback = "reason"
            elif kind == "agent_message" or (
                kind == "message" and p.get("role") == "assistant"
            ):
                fallback = "communicate"
        if row["type"] != "token_usage_record" or p["response_id"] in seen:
            continue
        seen.add(p["response_id"])
        u = token_usage(p["usage"])
        usage.update(u)
        if window:
            peak = max(peak or 0, u["total_tokens"] / window)
        steps.append((batch, fallback, u))
        batch, fallback = [], "unknown"

    # Outputs can follow the response usage record. Match by ID, never by order.
    previous = {}
    last_polls = last_failures = set()
    quiet_usage = Counter()
    rows = []
    streak = longest = 0
    for batch, fallback, u in steps:
        kinds, flags, polls, failures = set(), set(), set(), set()
        returned = failed = quiet = 0
        for call in batch:
            name, args = call["name"], call["args"]
            labels = activities(name, args, call["commands"])
            kinds.update(labels)
            if "result" not in call:
                continue
            returned += 1
            issues, poll, result = call["result"]
            if call["nonzero"] and name == "exec" and "tools.exec_command" in args:
                issues.add("failed_tool")
            key = hash((name, args))
            if "failed_tool" in issues:
                failed += 1
                failures.add((key, result))
            if poll:
                polls.add(poll)
                quiet += 1
            if previous.get(key) == result:
                issues.add("duplicate_call")
                if labels == {"read"} and not issues.intersection(
                    {"failed_tool", "output_bloat"}
                ):
                    issues.add("duplicate_read")
            previous[key] = result
            flags.update(issues)
        if failures & last_failures:
            flags.add("retry_loop")
        if polls & last_polls:
            flags.add("poll_loop")
        if polls:
            flags.add("empty_wait")
        if quiet and quiet == len(batch) and fallback != "communicate":
            quiet_usage.update(u)
            streak += 1
            longest = max(longest, streak)
        else:
            streak = 0
        last_polls, last_failures = polls, failures
        activity = "mixed" if len(kinds) > 1 else next(iter(kinds), fallback)
        rows.append(
            {
                "activity": activity,
                "flags": sorted(flags),
                "calls": len(batch),
                "returned": returned,
                "failed": failed,
                "input": u["input_tokens"],
                "output": u["output_tokens"],
            }
        )
    return {
        "steps": rows,
        "effort_changes": effort_changes,
        "peak": peak,
        "quiet_usage": quiet_usage,
        "longest_quiet": longest,
    }, usage or totals


def events(rows):
    meta = {"turns": 0}
    for event in rows:
        accumulate_event(meta, event)
    return meta


def accumulate_event(meta, event, *, received_at=None):
    kind = event.get("type")
    if kind == "thread.started" and isinstance(thread := event.get("thread_id"), str):
        try:
            meta["thread"] = str(UUID(thread))
        except ValueError:
            pass
    elif kind == "turn.started":
        meta["turns"] += 1
    elif kind == "turn.completed" and (usage := token_usage(event.get("usage"))):
        meta["usage"] = usage
    if diagnostic := cli_diagnostic(event):
        if diagnostic["classification"] == "rerouted":
            meta["rerouted"] = True
        return record_diagnostic(
            meta,
            kind,
            diagnostic,
            timestamp=received_at,
            timestamp_source="receipt" if received_at else "collection",
        )
    return None


def record_diagnostic(
    meta, event, classification, *, timestamp=None, timestamp_source="collection"
):
    if timestamp is None and timestamp_source == "collection":
        timestamp = datetime.now(UTC).isoformat()
    diagnostic = {
        "event": event,
        "timestamp": timestamp,
        "timestamp_source": timestamp_source,
        **classification,
    }
    if category := classification.get("permission"):
        permissions = meta.setdefault("permissions", [])
        if category not in permissions:
            permissions.append(category)
            permissions.sort()
    diagnostics = meta.setdefault("diagnostics", [])
    if len(diagnostics) >= 64:
        diagnostics.pop(0)
        meta["diagnostics_dropped"] = meta.get("diagnostics_dropped", 0) + 1
    diagnostics.append(diagnostic)
    return diagnostic


def cli_diagnostic(event):
    kind = event.get("type")
    item = event.get("item")
    if kind == "error":
        return error_diagnostic(event.get("message"))
    if kind == "turn.failed":
        error = event.get("error")
        return error_diagnostic(
            error.get("message") if isinstance(error, dict) else None
        )
    if kind != "item.completed" or not isinstance(item, dict):
        return None
    item_type = item.get("type")
    if item_type == "error":
        return error_diagnostic(
            item.get("message"), warning=item.get("severity") == "warning"
        )
    if item_type != "command_execution" or not (
        item.get("status") in ("failed", "declined")
        or (type(item.get("exit_code")) is int and item["exit_code"] != 0)
    ):
        return None
    output = item.get("aggregated_output")
    if isinstance(output, str):
        if FILE_DENIED.search(output):
            return {"classification": "permission", "permission": "file"}
        if SHELL_DENIED.search(output):
            return {"classification": "permission", "permission": "shell"}
    # The runtime also uses Declined for operational failures before launch.
    if item.get("status") == "declined":
        return {"classification": "command_declined"}
    return None


def error_diagnostic(message, *, warning=False):
    result = {"classification": "warning" if warning else "unknown"}
    if not isinstance(message, str):
        return result
    lower = message.lower()
    if lower.startswith(("reconnecting...", "model at capacity; retrying in ")):
        result.update(classification="transport", retry=True)
        if match := re.match(r"Reconnecting\.\.\. (\d{1,4})/(\d{1,4})\b", message):
            result.update(retry_attempt=int(match[1]), retry_limit=int(match[2]))
    if GUARDRAIL.search(message):
        result.update(classification="guardrail", permission="guardrail")
    elif SHELL_DENIED.search(message):
        result.update(classification="permission", permission="shell")
    elif message.startswith("Codex cannot access session files at ") and (
        " (permission denied)." in message
    ):
        result.update(classification="permission", permission="file")
    elif lower.startswith("model rerouted:"):
        result["classification"] = "rerouted"
    elif status := PROVIDER_HTTP.search(message):
        result.update(classification="provider_http", http_status=int(status[1]))
    elif lower.startswith(("model at capacity;", "selected model is at capacity.")):
        result["classification"] = "provider_capacity"
    elif lower.startswith("rate limit exceeded:"):
        result["classification"] = "provider_rate_limit"
    elif lower.startswith(
        ("stream disconnected before completion:", "request timed out")
    ):
        result["classification"] = "transport"
    return result


def record_patch_denial(meta, row, stderr):
    if not isinstance(stderr, str) or not (
        PATCH_DENIED.search(stderr) or FILE_DENIED.search(stderr)
    ):
        return
    try:
        timestamp = datetime.fromisoformat(row["timestamp"])
        timestamp = timestamp.astimezone(UTC).isoformat() if timestamp.tzinfo else None
    except (KeyError, ValueError, TypeError, OverflowError):
        timestamp = None
    record_diagnostic(
        meta,
        "patch.failed",
        {"classification": "permission", "permission": "file"},
        timestamp=timestamp,
        timestamp_source="rollout",
    )


def collect_trace(meta, rows):
    summary, usage = trace(rows, meta)
    if summary["steps"]:
        meta["behavior"] = summary
    if usage and "usage" not in meta:
        meta["partial_usage"] = usage


def collect(root):
    meta = events(records(root / "events.jsonl"))
    try:
        path = next((root / "home/sessions").rglob(f"rollout-*-{meta['thread']}.jsonl"))
        collect_trace(meta, records(path))
    except Exception as exc:  # noqa: BLE001 - optional telemetry
        meta["trace_error"] = type(exc).__name__
    return meta


if __name__ == "__main__":
    print(json.dumps(collect(Path("/tmp/sen"))))
