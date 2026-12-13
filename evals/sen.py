"""Harbor adapter for an existing Linux SEN CLI and its matching helper."""

import hashlib
import json
import os
import re
import shlex
import tempfile
import time
import tomllib
from difflib import SequenceMatcher
from pathlib import Path
from uuid import UUID

import lizard
from harbor.agents.base import BaseAgent

EFFORT = re.compile("none|minimal|low|medium|high|xhigh|max|ultra|persistent")
SNAPSHOT = """import json, pathlib
print(json.dumps({str(p): p.read_text(errors='replace')
    for p in pathlib.Path('/app').rglob('*.py')
    if not p.is_symlink() and p.is_file() and p.stat().st_size < 1000000
    and not any(part.startswith('.') for part in p.parts)}))
"""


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
        self, *, binary, hashes, config, config_hash, env_names, rates, **kwargs
    ):
        super().__init__(**kwargs)
        self.binary = Path(binary)
        self.hashes = hashes
        self.config = config
        self.config_hash = config_hash
        self.decision_dir = None
        self.env_names = env_names
        self.rates = rates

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
                enabled = cfg.get("system1", {}).get("enabled")
                if enabled and cfg.get("diagnostic_log_capture"):
                    root = Path("/tmp/sen/home") / cfg.get("log_dir", "log")
                    self.decision_dir = root / "system1"
            exports = Path(folder) / "env"
            exports.write_text(
                "".join(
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
        self.before = await snapshot(environment)

    async def run(self, instruction, environment, context):
        cmd = shlex.join(
            [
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
        start = time.monotonic()
        result = await environment.exec(
            "set -e; . /tmp/sen/env; rm /tmp/sen/env; export CODEX_HOME=/tmp/sen/home; exec "
            + cmd
            + " > /tmp/sen/events.jsonl 2>/tmp/sen/stderr"
        )
        context.metadata = {"seconds": time.monotonic() - start}
        await environment.exec("rm -f /tmp/sen/home/auth.json")
        # Docker Compose combines stderr with stdout, so read the JSONL separately.
        with tempfile.TemporaryDirectory() as folder:
            events = Path(folder) / "events.jsonl"
            await environment.download_file("/tmp/sen/events.jsonl", events)
            self.read_usage(events, context)
            if self.decision_dir:
                meta = context.metadata
                meta["system1"] = {"efforts": [], "nonaccepted": 0, "missing": 1}
                thread = str(UUID(meta["thread"]))
                source = self.decision_dir / thread / "decision.jsonl"
                log = Path(folder) / "decision.jsonl"
                await environment.download_file(str(source), log)
                meta["system1"] = decision_summary(log, thread)
                if not meta["system1"]["efforts"] or meta["system1"]["missing"]:
                    raise RuntimeError("Incomplete System1 step evidence")
        if result.return_code or "usage" not in context.metadata:
            raise RuntimeError(
                f"SEN did not complete a turn (exit {result.return_code})"
            )
        after = await snapshot(environment)
        if self.before is not None and after is not None and (self.before or after):
            added = delta = 0
            for name in self.before.keys() | after.keys():
                old = self.before.get(name, "")
                new = after.get(name, "")
                if old == new:
                    continue
                diff = SequenceMatcher(None, old.splitlines(), new.splitlines())
                added += sum(
                    end - start
                    for op, _, _, start, end in diff.get_opcodes()
                    if op != "equal"
                )
                delta += complexity(name, new) - complexity(name, old)
            context.metadata.update(added=added, complexity=delta)

    def read_usage(self, events, context):
        for line in events.read_bytes().splitlines():
            event = json.loads(line)
            if event["type"] == "thread.started":
                context.metadata["thread"] = event["thread_id"]
            if event["type"] != "turn.completed":
                continue
            usage = event["usage"]
            context.metadata["usage"] = usage
            context.n_input_tokens = usage["input_tokens"]
            context.n_cache_tokens = usage["cached_input_tokens"]
            context.n_output_tokens = usage["output_tokens"]
            write = usage.get("cache_write_input_tokens", 0)
            fresh = context.n_input_tokens - context.n_cache_tokens - write
            if self.rates and fresh >= 0 and context.n_input_tokens > 0:
                counts = [fresh, context.n_cache_tokens, write, context.n_output_tokens]
                context.cost_usd = (
                    sum(n * p for n, p in zip(counts, self.rates, strict=True)) / 1e6
                )


def decision_summary(log, thread):
    pending = set()
    efforts = []
    nonaccepted = missing = 0
    for row in map(json.loads, log.read_bytes().splitlines()):
        if row["thread_id"] != thread or row["purpose"] != "step":
            continue
        attempt = row["attempt_id"]
        if row["phase"] == "start" and attempt not in pending:
            pending.add(attempt)
            continue
        if row["phase"] != "end" or attempt not in pending:
            missing += 1
            continue
        pending.remove(attempt)
        effort = row["selected_effort"]
        if row["disposition"] not in ("applied", "unchanged"):
            nonaccepted += 1
        elif row["api"] == "success" and EFFORT.fullmatch(effort or ""):
            efforts.append(effort)
        else:
            missing += 1
    missing += len(pending)
    return {"efforts": efforts, "nonaccepted": nonaccepted, "missing": missing}
