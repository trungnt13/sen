"""Harbor adapter for an existing Linux SEN CLI and its matching helper."""

import asyncio
import hashlib
import json
import os
import shlex
import tempfile
import time
import tomllib
from collections import Counter
from difflib import SequenceMatcher
from pathlib import Path
from uuid import UUID

import certifi
import lizard
from harbor.agents.base import BaseAgent

EFFORTS = ["none", "minimal", "low", "medium", "high", "xhigh", "max"]
SNAPSHOT = """import json, pathlib
print(json.dumps({str(p): p.read_text(errors='replace')
    for p in pathlib.Path('/app').rglob('*.py')
    if not p.is_symlink() and p.is_file() and p.stat().st_size < 1000000
    and not any(part.startswith('.') for part in p.parts)}))
"""
PARTIAL_USAGE = """import json, pathlib
from uuid import UUID

thread = None
rerouted = False
with pathlib.Path('/tmp/sen/events.jsonl').open('rb') as stream:
    for line in stream:
        if not line.endswith(b'\\n'):
            break
        event = json.loads(line)
        if event['type'] == 'thread.started':
            thread = UUID(event['thread_id'])
        item = event.get('item', {})
        if item.get('type') == 'error' and item['message'].startswith('model rerouted:'):
            rerouted = True

sessions = pathlib.Path('/tmp/sen/home/sessions')
rollout = next(sessions.rglob(f'rollout-*-{thread}.jsonl'), None) if thread else None
if rollout is not None:
    keys = ('input_tokens', 'cached_input_tokens', 'cache_write_input_tokens',
            'output_tokens', 'reasoning_output_tokens')
    usage = dict.fromkeys(keys, 0)
    previous = usage.copy()
    with rollout.open('rb') as stream:
        for line in stream:
            if not line.endswith(b'\\n'):
                break
            row = json.loads(line)
            if row['type'] != 'event_msg' or row['payload']['type'] != 'token_count':
                continue
            if info := row['payload']['info']:
                total = info['total_token_usage']
                # Like exec, retain observed usage across a compaction reset.
                for key in keys:
                    count = total.get(key, 0)
                    usage[key] += max(0, count - previous[key])
                    previous[key] = count
    if any(usage.values()):
        print(json.dumps([usage, rerouted]))
"""


def system1_enabled(cfg):
    return cfg.get("system1", cfg.get("adaptive_reasoning", {})).get("enabled", False)


async def snapshot(environment):
    result = await environment.exec("python3 -I -c " + shlex.quote(SNAPSHOT))
    if result.return_code:
        return None
    try:
        return json.loads(result.stdout)
    except json.JSONDecodeError:
        return None


def complexity(name, source):
    analysis = lizard.analyze_file.analyze_source_code(name, source)
    return sum(f.cyclomatic_complexity for f in analysis.function_list)


class Sen(BaseAgent):
    @staticmethod
    def name():
        return "sen"

    def version(self):
        return self.hashes[0][:12]

    def __init__(
        self,
        *,
        binary,
        hashes,
        config,
        config_hash,
        env_names,
        rates,
        timeout,
        **kwargs,
    ):
        super().__init__(**kwargs)
        self.binary = Path(binary)
        self.hashes = hashes
        self.config = config
        self.config_hash = config_hash
        self.decision_dir = None
        self.env_names = env_names
        self.rates = rates
        self.timeout = timeout

    async def setup(self, environment):
        # Keep credentials out of TrialConfig, Docker command arguments and logs.
        result = await environment.exec(
            "umask 077; mkdir /tmp/sen && mkdir /tmp/sen/home"
        )
        if result.return_code:
            raise RuntimeError("Cannot create isolated SEN home")
        for suffix in ("", "-code-mode-host"):
            await environment.upload_file(
                self.binary.with_name(self.binary.name + suffix),
                "/tmp/sen/codex" + suffix,
            )
        sums = f"{self.hashes[0]}  codex\n{self.hashes[1]}  codex-code-mode-host"
        verified = await environment.exec(
            f"cd /tmp/sen && echo {shlex.quote(sums)} | sha256sum -c -"
        )
        if verified.return_code:
            raise RuntimeError("Uploaded SEN binary or helper hash mismatch")
        with tempfile.TemporaryDirectory() as folder:
            if self.config:
                config = Path(folder) / "config.toml"
                raw = Path(self.config).read_bytes()
                if hashlib.sha256(raw).hexdigest() != self.config_hash:
                    raise ValueError("SEN config changed during evaluation")
                config.write_bytes(raw)
                await environment.upload_file(config, "/tmp/sen/home/config.toml")
                cfg = tomllib.loads(raw.decode())
                if system1_enabled(cfg) and cfg.get("diagnostic_log_capture"):
                    root = Path("/tmp/sen/home") / cfg.get("log_dir", "log")
                    self.decision_dir = root / "system1"
            # Minimal Ubuntu task images can lack a CA bundle. Supply it to SEN
            # without installing software or changing the task's system trust.
            bundle = await environment.exec(
                "test -s /etc/ssl/certs/ca-certificates.crt"
            )
            if bundle.return_code:
                await environment.upload_file(Path(certifi.where()), "/tmp/sen/ca.pem")
            exports = Path(folder) / "env"
            exports.write_text(
                (
                    "export CODEX_CA_CERTIFICATE=/tmp/sen/ca.pem\n"
                    if bundle.return_code
                    else ""
                )
                + "".join(
                    f"export {name}={shlex.quote(os.environ[name])}\n"
                    for name in self.env_names
                )
            )
            await environment.upload_file(exports, "/tmp/sen/env")
        if auth := os.getenv("SEN_EVAL_AUTH"):
            record = json.loads(Path(auth).read_text())
            if (record.get("tokens") or {}).get("refresh_token"):
                raise ValueError("Use a dedicated access-only auth file")
            await environment.upload_file(auth, "/tmp/sen/home/auth.json")
        check = await environment.exec(
            "chmod 700 /tmp/sen/codex* && /tmp/sen/codex --version"
        )
        if check.return_code:
            raise RuntimeError("SEN binary cannot run in task image")
        self.environment = environment
        self.before = await snapshot(environment)

    async def run(self, instruction, environment, context):
        cmd = shlex.join(
            [
                # Cancelling docker compose exec alone may leave SEN running.
                "timeout",
                "--kill-after=2s",
                str(self.timeout),
                "/tmp/sen/codex",
                "--no-daemon",
                "exec",
                "--json",
                "--skip-git-repo-check",
                "--dangerously-bypass-approvals-and-sandbox",
                "--model",
                self.model_name,
                "--",
                instruction,
            ]
        )
        # Mark expected evidence before the command can time out.
        context.metadata = {"system1": {"missing": 1}} if self.decision_dir else {}
        start = time.monotonic()
        result = await environment.exec(
            "set -e; . /tmp/sen/env; rm /tmp/sen/env; export CODEX_HOME=/tmp/sen/home; exec "
            + cmd
            + " > /tmp/sen/events.jsonl 2>/tmp/sen/stderr"
        )
        elapsed = time.monotonic() - start
        if result.return_code == 124 or (
            result.return_code == 137 and elapsed >= self.timeout + 2
        ):
            raise TimeoutError("SEN reached its in-container deadline")
        context.metadata["seconds"] = elapsed
        if result.return_code:
            raise RuntimeError(f"SEN exited with {result.return_code}")

    async def collect(self, event):
        # AGENT_END also fires when Harbor cancels run(). Preserve that timeout.
        context = event.result.agent_result
        if context is None or context.metadata is None:
            return
        if "seconds" not in context.metadata:
            try:
                async with asyncio.timeout(5):
                    # Keep rollouts in the container; return only observed token counts.
                    result = await self.environment.exec(
                        shlex.join(["python3", "-I", "-c", PARTIAL_USAGE])
                    )
                    if not result.return_code and result.stdout:
                        usage, rerouted = json.loads(result.stdout)
                        context.metadata["partial_usage"] = usage
                        if rerouted:
                            context.metadata["rerouted"] = True
                        if (
                            not rerouted
                            and (cost := self.estimate_cost(usage)) is not None
                        ):
                            # Do not put an incomplete estimate in the full-cost column.
                            context.metadata["partial_cost_usd"] = cost
            except Exception as exc:  # noqa: BLE001 - preserve timeout classification
                context.metadata["partial_usage_error"] = type(exc).__name__
            return
        try:
            async with asyncio.timeout(60):
                await self.measure(context)
        except Exception as exc:  # noqa: BLE001 - measurement must not replace the grader outcome
            context.metadata["measurement_error"] = type(exc).__name__

    async def measure(self, context):
        environment = self.environment
        await environment.exec("rm -f /tmp/sen/home/auth.json")
        # Docker Compose combines stderr with stdout, so read the JSONL separately.
        with tempfile.TemporaryDirectory() as folder:
            events = Path(folder) / "events.jsonl"
            await environment.download_file("/tmp/sen/events.jsonl", events)
            self.read_usage(events, context)
            if self.decision_dir:
                meta = context.metadata
                thread = str(UUID(meta["thread"]))
                source = self.decision_dir / thread / "decision.jsonl"
                log = Path(folder) / "decision.jsonl"
                await environment.download_file(str(source), log)
                meta["system1"] = decision_summary(log, thread)
        if "usage" not in context.metadata:
            context.metadata["measurement_error"] = "missing turn completion"
        after = await snapshot(environment)
        if self.before is not None and after is not None and (self.before or after):
            context.metadata.update(
                await asyncio.to_thread(code_delta, self.before, after)
            )

    def read_usage(self, events, context):
        for line in events.read_bytes().splitlines():
            event = json.loads(line)
            if event["type"] == "thread.started":
                context.metadata["thread"] = event["thread_id"]
            item = event.get("item", {})
            if item.get("type") == "error" and item["message"].startswith(
                "model rerouted:"
            ):
                context.metadata["rerouted"] = True
                context.cost_usd = None
            if event["type"] != "turn.completed":
                continue
            usage = event["usage"]
            context.metadata["usage"] = usage
            context.n_input_tokens = usage["input_tokens"]
            context.n_cache_tokens = usage["cached_input_tokens"]
            context.n_output_tokens = usage["output_tokens"]
            if (
                not context.metadata.get("rerouted")
                and (cost := self.estimate_cost(usage)) is not None
            ):
                context.cost_usd = cost

    def estimate_cost(self, usage):
        input_tokens = usage["input_tokens"]
        cached = usage["cached_input_tokens"]
        write = usage.get("cache_write_input_tokens", 0)
        fresh = input_tokens - cached - write
        if self.rates and input_tokens > 0 and fresh >= 0:
            counts = [fresh, cached, write, usage["output_tokens"]]
            return sum(n * p for n, p in zip(counts, self.rates, strict=True)) / 1e6
        return None


def code_delta(before, after):
    added = delta = 0
    for name in before.keys() | after.keys():
        old = before.get(name, "")
        new = after.get(name, "")
        if old == new:
            continue
        diff = SequenceMatcher(None, old.splitlines(), new.splitlines())
        added += sum(
            end - start for op, _, _, start, end in diff.get_opcodes() if op != "equal"
        )
        delta += complexity(name, new) - complexity(name, old)
    return {"added": added, "complexity": delta}


def decision_summary(log, thread):
    pending = {}
    seen = set()
    efforts = []
    failures = Counter()
    selected = []
    missing = elapsed = escalations = reversals = requests = warmups = 0
    last_raise = None
    for row in map(json.loads, log.read_bytes().splitlines()):
        if row["thread_id"] != thread:
            continue
        if row["purpose"] == "warmup":
            warmups += row["phase"] == "end" and row["http_attempted"]
            continue
        if row["purpose"] != "step":
            continue
        attempt = row["attempt_id"]
        if row["phase"] == "start" and attempt not in seen:
            seen.add(attempt)
            pending[attempt] = row["current_effort"]
            continue
        if row["phase"] != "end" or attempt not in pending:
            missing += 1
            last_raise = None
            continue
        previous = pending.pop(attempt)
        elapsed += row["elapsed_ms"]
        requests += row["http_attempted"]
        effort = row["selected_effort"]
        disposition = row["disposition"]
        if disposition == "selected":
            # Native selection is not confirmation from the runtime.
            if row["api"] == "success" and effort in EFFORTS:
                selected.append(effort)
            else:
                missing += 1
        elif disposition not in ("applied", "unchanged"):
            failures[row["api"] if row["api"] != "success" else disposition] += 1
        elif row["api"] != "success" or effort not in EFFORTS:
            missing += 1
        else:
            efforts.append(effort)
            reversals += last_raise == (effort, previous)
            if previous in EFFORTS and EFFORTS.index(effort) > EFFORTS.index(previous):
                escalations += 1
                last_raise = (previous, effort)
                continue
        last_raise = None
    return {
        "efforts": efforts,
        "failures": failures,
        "nonaccepted": failures.total(),
        "selected": selected,
        "missing": missing + len(pending),
        "elapsed_ms": elapsed,
        "escalations": escalations,
        "reversals": reversals,
        "requests": requests,
        "warmups": warmups,
    }
