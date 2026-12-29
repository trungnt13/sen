"""Harbor adapter for an existing Linux SEN CLI and its matching helper."""

import asyncio
import base64
import hashlib
import json
import os
import re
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
from audit import MAX_SOURCE_BYTES, collect_audit, collect_stderr, stream_events
from harbor.agents.base import BaseAgent
from steps import EFFORTS, events, records

SNAPSHOT = """import json, pathlib
print(json.dumps({str(p): p.read_text(errors='replace')
    for p in pathlib.Path('/app').rglob('*.py')
    if not p.is_symlink() and p.is_file() and p.stat().st_size < 1000000
    and not any(part.startswith('.') for part in p.parts)}))
"""
COLLECT = shlex.join(
    ["python3", "-I", "-c", Path(__file__).with_name("steps.py").read_text()]
)
TASK_DEADLINE = re.compile(
    r"^You have [0-9]+ seconds to complete this task\.", re.MULTILINE
)


def system1_enabled(cfg):
    return cfg.get("system1", cfg.get("adaptive_reasoning", {})).get("enabled", False)


def uses_external_selector(cfg):
    policy = cfg.get("system1", cfg.get("adaptive_reasoning", {}))
    return system1_enabled(cfg) and (
        policy.get("profile") != "self" or "self" in policy.get("profiles", {})
    )


def codex_login():
    home = Path(os.getenv("CODEX_HOME") or Path.home() / ".codex")
    try:
        record = json.loads((home / "auth.json").read_bytes())
        tokens = record["tokens"]
        token, account = tokens["access_token"], tokens["account_id"]
        _, payload, _ = token.split(".")
        expires = json.loads(base64.urlsafe_b64decode(payload + "=="))["exp"]
        if (
            record.get("auth_mode", "chatgpt") != "chatgpt"
            or not isinstance(account, str)
            or not account
            or type(expires) is not int
        ):
            raise ValueError
        # Match SEN's external-token login. Never copy the ID or refresh token.
        return {
            "auth_mode": "chatgptAuthTokens",
            "tokens": {
                "id_token": token,
                "access_token": token,
                "account_id": account,
                "refresh_token": "",
            },
            "last_refresh": record["last_refresh"],
        }, expires
    except (OSError, ValueError, KeyError, TypeError, AttributeError):
        raise SystemExit(
            "Sign in to Codex with ChatGPT (CODEX_HOME/auth.json)"
        ) from None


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


def credential_values(values, login):
    secrets = set(values)
    if login:
        tokens = login["tokens"]
        secrets.update((tokens["access_token"], tokens["account_id"]))
    return secrets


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
        pass_env,
        rates,
        timeout,
        audit=False,
        model_api_key_name=None,
        **kwargs,
    ):
        if audit and env_names.keys() - {
            "CODEX_API_KEY",
            "JEV_API_KEY",
            "SEN_EVAL_DECISIONS_KEY",
        }:
            raise ValueError("Unexpected audit credential name")
        super().__init__(**kwargs)
        self.binary = Path(binary)
        self.hashes = hashes
        self.config = config
        self.config_hash = config_hash
        self.decision_dir = None
        self.self_directed = False
        self.login = None
        self.env = {name: os.environ[source] for name, source in env_names.items()}
        self.pass_env = pass_env
        self.rates = rates
        self.timeout = timeout
        self.audit = audit

    @property
    def secrets(self):
        return credential_values(self.env.values(), self.login)

    async def setup(self, environment):
        # Keep credentials out of TrialConfig, Docker command arguments and logs.
        result = await environment.exec(
            "chmod 700 /tmp/sen /tmp/sen/home"
            if self.audit
            else "umask 077; mkdir /tmp/sen && mkdir /tmp/sen/home"
        )
        if result.return_code:
            raise RuntimeError("Cannot create isolated SEN home")
        for suffix in ("", "-code-mode-host"):
            await environment.upload_file(
                self.binary.with_name(self.binary.name + suffix),
                "/tmp/sen/codex" + suffix,
            )
        sums = f"{self.hashes[0]}  codex\n{self.hashes[1]}  codex-code-mode-host"
        with tempfile.TemporaryDirectory() as folder:
            cfg = {}
            if self.config:
                config = Path(folder) / "config.toml"
                raw = Path(self.config).read_bytes()
                if hashlib.sha256(raw).hexdigest() != self.config_hash:
                    raise ValueError("SEN config changed during evaluation")
                config.write_bytes(raw)
                # Docker cp can write beneath a tmpfs mount. Move into the home inside Docker.
                await environment.upload_file(config, "/tmp/sen/config.toml")
                sums += f"\n{self.config_hash}  home/config.toml"
                cfg = tomllib.loads(raw.decode())
                if system1_enabled(cfg) and cfg.get("diagnostic_log_capture"):
                    self.self_directed = not uses_external_selector(cfg)
                    root = Path("/tmp/sen/home") / cfg.get("log_dir", "log")
                    self.decision_dir = root / "system1"
            install = "mv config.toml home/ && " if self.config else ""
            verified = await environment.exec(
                f"cd /tmp/sen && {install}echo {shlex.quote(sums)} | sha256sum -c -"
            )
            if verified.return_code:
                raise RuntimeError(
                    "Uploaded SEN binary, helper or config hash mismatch"
                )
            # Minimal Ubuntu task images can lack a CA bundle. Supply it to SEN
            # without installing software or changing the task's system trust.
            bundle = await environment.exec(
                "test -s /etc/ssl/certs/ca-certificates.crt"
            )
            if bundle.return_code:
                await environment.upload_file(Path(certifi.where()), "/tmp/sen/ca.pem")
            if not self.audit:
                if self.login:
                    auth_file = Path(folder) / "auth.json"
                    auth_file.write_text(json.dumps(self.login))
                    await environment.upload_file(auth_file, "/tmp/sen/home/auth.json")
                elif (
                    "OPENAI_API_KEY" in self.env
                    and not os.getenv("SEN_EVAL_AUTH")
                    and cfg.get("model_provider", "openai") == "openai"
                ):
                    self.env.setdefault("CODEX_API_KEY", self.env["OPENAI_API_KEY"])
                variables = {name: os.environ[name] for name in self.pass_env}
                variables.update(self.env)
                if bundle.return_code:
                    variables["CODEX_CA_CERTIFICATE"] = "/tmp/sen/ca.pem"
                exports = Path(folder) / "env"
                exports.write_text(
                    "".join(
                        f"export {name}={shlex.quote(value)}\n"
                        for name, value in variables.items()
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
        allowance = f"You have {self.timeout} seconds to complete this task."
        instruction, replaced = TASK_DEADLINE.subn(allowance, instruction)
        if not replaced:
            instruction = f"{instruction.rstrip()}\n\n{allowance}\n"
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
        context.metadata = {
            "deadline_seconds": self.timeout,
            "instruction_sha256": hashlib.sha256(instruction.encode()).hexdigest(),
            "permissions": [],
            "diagnostics": [],
        }
        if self.decision_dir:
            context.metadata["system1"] = {"missing": 1}
        if self.audit:
            context.metadata["audit"] = {}
        start = time.monotonic()
        command = f"export CODEX_HOME=/tmp/sen/home; exec {cmd} 2>/tmp/sen/stderr"
        if self.audit:
            result = await stream_events(environment, self, command, context.metadata)
        else:
            result = await environment.exec(
                "set -e; . /tmp/sen/env; rm /tmp/sen/env; "
                + command
                + " > /tmp/sen/events.jsonl"
            )
        elapsed = time.monotonic() - start
        context.metadata["exit_code"] = result.return_code
        if result.return_code == 124 or (
            result.return_code == 137 and elapsed >= self.timeout + 2
        ):
            context.metadata["timeout_seconds"] = elapsed
            raise TimeoutError("SEN reached its in-container deadline")
        context.metadata["seconds"] = elapsed
        if result.return_code:
            raise RuntimeError(f"SEN exited with {result.return_code}")

    async def collect(self, event):
        # AGENT_END also fires when Harbor cancels run(). Preserve that timeout.
        context = event.result.agent_result
        if context is None or context.metadata is None:
            return
        meta = context.metadata
        stopped = "seconds" not in meta
        try:
            async with asyncio.timeout(5 if stopped and not self.audit else 60):
                await self.environment.exec("rm -f /tmp/sen/home/auth.json")
                if self.audit:
                    await collect_audit(self.environment, self, meta)
                else:
                    result = await self.environment.exec(COLLECT)
                    try:
                        summary = (
                            json.loads(result.stdout)
                            if not result.return_code
                            else None
                        )
                    except ValueError:
                        # Docker Compose can mix stderr warnings into stdout.
                        summary = None
                    if not summary:
                        # Preserve CLI accounting even on images without Python.
                        with tempfile.TemporaryDirectory() as folder:
                            path = Path(folder) / "events.jsonl"
                            await self.environment.download_file(
                                "/tmp/sen/events.jsonl", path
                            )
                            summary = events(records(path))
                    meta.update(summary)
                if stopped or meta.get("exit_code"):
                    await collect_stderr(self.environment, meta)
                usage = meta.get("usage")
                if usage:
                    context.n_input_tokens = usage["input_tokens"]
                    context.n_cache_tokens = usage["cached_input_tokens"]
                    context.n_output_tokens = usage["output_tokens"]
                    if not meta.get("rerouted"):
                        context.cost_usd = self.estimate_cost(usage)
                elif not stopped:
                    meta["measurement_error"] = "missing turn completion"
                if self.rates and not meta.get("rerouted"):
                    if partial := meta.get("partial_usage"):
                        meta["partial_cost_usd"] = self.estimate_cost(partial)
                    if behavior := meta.get("behavior"):
                        quiet = behavior["quiet_usage"]
                        behavior["quiet_cost"] = (
                            self.estimate_cost(quiet) if quiet else 0
                        )
                await self.measure(meta)
        except Exception as exc:  # noqa: BLE001 - preserve timeout and grader outcome
            key = "partial_usage_error" if stopped else "measurement_error"
            meta[key] = type(exc).__name__

    async def measure(self, meta):
        environment = self.environment
        if self.decision_dir:
            thread = str(UUID(meta["thread"]))
            source = self.decision_dir / thread / "decision.jsonl"
            # Read inside the container: a task can replace logs with symlinks.
            command = shlex.join(["head", "-c", str(MAX_SOURCE_BYTES + 1), str(source)])
            if self.self_directed:
                # The runtime opens its log lazily. No file is not proof of zero calls.
                command = f"if test -e {shlex.quote(str(source))}; then {command}; fi"
            result = await environment.exec(command)
            if result.return_code or len(result.stdout.encode()) > MAX_SOURCE_BYTES:
                raise ValueError("Missing or oversized System1 log")
            if self.self_directed and not result.stdout:
                meta["system1"] = {"self_log_absent": True, "missing": 0}
            else:
                meta["system1"] = decision_summary(
                    result.stdout, thread, self.self_directed
                )
        if "seconds" not in meta:
            return
        after = await snapshot(environment)
        if self.before is not None and after is not None and (self.before or after):
            meta.update(await asyncio.to_thread(code_delta, self.before, after))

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


def decision_summary(log, thread, self_directed=False):
    purpose, success = (
        ("self_directed", "not_used") if self_directed else ("step", "success")
    )
    pending = {}
    seen = set()
    efforts = []
    applied = []
    failures = Counter()
    selected = []
    missing = elapsed = escalations = reversals = requests = warmups = 0
    last_raise = None
    for row in map(json.loads, log.splitlines()):
        if row["thread_id"] != thread:
            continue
        if row["purpose"] == "warmup":
            warmups += row["phase"] == "end" and row["http_attempted"]
            continue
        if row["purpose"] != purpose:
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
            reason = row["api"] if row["api"] != success else disposition
            if reason not in (
                "timeout",
                "error",
                "cancelled",
                "rejected",
                "superseded",
                "target_unavailable",
            ):
                reason = "unknown"
            failures[reason] += 1
        elif row["api"] != success or effort not in EFFORTS:
            missing += 1
        else:
            efforts.append(effort)
            if disposition == "applied":
                applied.append(effort)
            reversals += last_raise == (effort, previous)
            if previous in EFFORTS and EFFORTS.index(effort) > EFFORTS.index(previous):
                escalations += 1
                last_raise = (previous, effort)
                continue
        last_raise = None
    return {
        "efforts": efforts,
        "applied": applied,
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
