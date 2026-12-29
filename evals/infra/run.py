"""Compare SEN releases, models or configs on the same Harbor tasks."""

import argparse
import asyncio
import fcntl
import hashlib
import json
import os
import random
import shutil
import sqlite3
import time
import tomllib
from itertools import product
from pathlib import Path

from audit import credential_artifacts
from grades import verifier_checks
from harbor.models.trial.config import AgentConfig, TaskConfig, TrialConfig
from harbor.models.trial.result import TrialResult
from harbor.tasks.client import TaskClient
from harbor.trial.hooks import TrialEvent
from harbor.trial.trial import Trial
from report import report
from sen import (
    codex_login,
    credential_values,
    system1_enabled,
    uses_external_selector,
)
from storage import index, write_receipt

ROOT = Path.cwd()
RATES = tomllib.loads(Path(__file__).with_name("models.toml").read_text())
SUITE = tomllib.loads((ROOT / "tasks.toml").read_text())
LOCAL = SUITE.get("local", [])
DEFAULT_CONFIG = SUITE.get("config", "sen-optimized.toml")


def digest(path):
    with path.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def agents(args, parser):
    if args.check:
        return [
            AgentConfig(name=name, override_timeout_sec=args.timeout)
            for name in ("nop", "oracle")
        ]
    if LOCAL and (os.getenv("SEN_EVAL_AUTH") or len(args.env) > 1):
        parser.error("use at most one --env NAME; unset SEN_EVAL_AUTH")
    if args.env == ["JEV_API_KEY"] and not os.getenv("SEN_EVAL_AUTH"):
        parser.error("JEV_API_KEY is automatic; --env selects the inference key")
    if args.baseline and not args.candidate:
        parser.error("--baseline needs --candidate")
    configs = args.configs or [ROOT / DEFAULT_CONFIG]
    if sum([bool(args.baseline), len(args.models) > 1, len(configs) > 1]) > 1:
        parser.error("vary one axis at a time: binary, model or config")
    binaries = [args.candidate or shutil.which("codex")]
    if args.baseline:
        binaries.insert(0, args.baseline)
    for name in args.env:
        if not name.isidentifier() or not name.isascii() or name not in os.environ:
            parser.error(f"invalid or missing environment variable: {name}")
    builds = []
    for binary in binaries:
        if not binary:
            parser.error("pass --candidate or put codex on PATH")
        cli = Path(binary).resolve(strict=True)
        helper = cli.with_name(cli.name + "-code-mode-host")
        builds.append((str(cli), [digest(cli), digest(helper)]))
    profiles = []
    for config in configs:
        raw = config.read_bytes()
        cfg = tomllib.loads(raw.decode())
        if system1_enabled(cfg) and not cfg.get("diagnostic_log_capture"):
            parser.error(
                "System1 requires diagnostic_log_capture = true for evaluation"
            )
        env, hosts = credentials(cfg, args, parser)
        profiles.append(
            (str(config.resolve()), hashlib.sha256(raw).hexdigest(), env, hosts)
        )
    return [
        AgentConfig(
            import_path="sen:Sen",
            model_name=model,
            skip_model_parsing=True,
            model_api_key_name=next(iter(env.values()), None),
            exclude_logs=["*"] if LOCAL else [],
            extra_allowed_hosts=hosts,
            # The in-container timer owns the deadline. Allow for shutdown and Docker I/O.
            override_timeout_sec=args.timeout + 5,
            kwargs={
                **({"audit": True} if LOCAL else {}),
                "binary": cli,
                "timeout": args.timeout,
                "hashes": hashes,
                "config": config,
                "config_hash": config_hash,
                "env_names": env,
                "pass_env": [] if LOCAL else sorted(set(args.env) - env.keys()),
                "rates": None if args.oauth else args.rates or RATES.get(model),
            },
        )
        for (cli, hashes), (config, config_hash, env, hosts), model in product(
            builds, profiles, args.models
        )
    ]


def credentials(cfg, args, parser):
    """Map container variables to host names, never values in the saved plan."""
    provider = cfg.get("model_provider", "openai")
    official = provider == "openai" and not cfg.keys() & {
        "openai_base_url",
        "chatgpt_base_url",
        "model_providers",
        "external_models",
        "profile",
    }
    if args.oauth and not official:
        parser.error("use explicit --env credentials for custom inference routes")
    hosts = []
    if LOCAL:
        from offline import validate_profile

        validate_profile(cfg, parser)
        env = {"CODEX_API_KEY": args.env[0]} if args.env else {}
        hosts = ["chatgpt.com" if args.oauth else "api.openai.com"]
    else:
        # --env also forwards non-secret settings. Do not redact a flag like "1".
        keys = {
            "CODEX_API_KEY",
            "OPENAI_API_KEY",
            "JEV_API_KEY",
            "SEN_EVAL_DECISIONS_KEY",
        }
        for info in cfg.get("model_providers", {}).values():
            keys.add(info.get("env_key"))
            keys.update(info.get("env_http_headers", {}).values())
        env = {name: name for name in args.env if name in keys}
    if uses_external_selector(cfg):
        policy = cfg.get("system1", cfg.get("adaptive_reasoning"))
        name = policy.get("profile")
        profile = policy.get("profiles", {}).get(name)
        if profile is None:
            profile = {
                "jev": {"protocol": "typesafe", "api_key_env": "JEV_API_KEY"},
                "decision_api": {
                    "protocol": "openai",
                    "api_key_env": "OPENAI_API_KEY",
                },
            }.get(name, {})
        protocol = profile.get("protocol", profile.get("backend"))
        target = profile.get("api_key_env")
        if not target:
            parser.error("select a System1 profile with an API key variable")
        if target in {"OPENAI_API_KEY", "CODEX_API_KEY"} and (
            args.oauth or os.getenv("SEN_EVAL_AUTH") or not official
        ):
            parser.error("use a separate selector key as in openai-decisions.toml")
        if not LOCAL and target in args.env:
            env[target] = target
        elif "endpoint" in profile:
            parser.error(f"pass --env {target} for a custom selector endpoint")
        elif protocol == "typesafe" and target == "JEV_API_KEY":
            env[target] = target
            if LOCAL:
                hosts.append("api.typesafe.ai")
        elif (
            protocol == "openai"
            and target in {"SEN_EVAL_DECISIONS_KEY", "OPENAI_API_KEY"}
            and official
        ):
            env[target] = env.get("CODEX_API_KEY", "OPENAI_API_KEY")
            if LOCAL and args.oauth:
                hosts.append("api.openai.com")
        else:
            parser.error(f"pass --env {target} for the selected System1 profile")
    for source in set(env.values()):
        key = os.getenv(source, "")
        if not key.strip() or "\n" in key or "\r" in key:
            parser.error(f"set {source} to a single-line value")
    return env, hosts


def tasks_for_run(selection, directory, parser):
    public = SUITE.get("public", {})
    private = SUITE.get("private", {}).get("tasks", [])
    groups = dict(public=public, private=private, **SUITE.get("groups", {}))
    names = dict.fromkeys(name for key in selection for name in groups.get(key, [key]))
    tasks = {}
    for name in names:
        if name in LOCAL:
            tasks[name] = TaskConfig(path=ROOT / "tasks" / name)
        elif name in public:
            package, rev = public[name].split("@")
            tasks[name] = TaskConfig(name=package, ref=rev)
        elif name in private:
            # Freeze one standalone Harbor task for all variants and repeats.
            path = directory / "tasks" / name
            if (path / "task.toml").exists():
                tasks[name] = TaskConfig(path=path)
                continue
            for source in ("_base", name):
                shutil.copytree(
                    ROOT / "tasks" / source,
                    path,
                    dirs_exist_ok=True,
                    symlinks=True,
                    ignore=shutil.ignore_patterns("__pycache__"),
                )
            tasks[name] = TaskConfig(path=path)
        else:
            parser.error(f"unknown task: {name}")
    if not tasks:
        parser.error("no tasks selected")
    return tasks


def schedule(tasks, variants, repeats, seed):
    rng = random.Random(seed)
    # Rotate each shuffled order so every variant gets every launch position.
    orders = {name: rng.sample(range(variants), variants) for name in tasks}
    for repeat in range(1, repeats + 1):
        for name in rng.sample(list(tasks), len(tasks)):
            order = orders[name]
            for position, i in enumerate(order):
                yield name, repeat, position, i
            orders[name] = order[1:] + order[:1]


def outcome(result, name, trial_dir, *, cancelled=False):
    # A saved artifact can pass grading after the agent missed its deadline.
    agent = result.agent_result
    meta = dict(agent.metadata or {}) if agent else {}
    meta["artifact"] = "ungraded"
    if result.reward_valid:
        rewards = result.verifier_result.rewards
        meta["artifact"] = "pass" if rewards["reward"] == 1 else "fail"
        if checks := verifier_checks(name, trial_dir / "verifier", rewards):
            meta["checks"] = checks
    if cancelled and not (result.finished_at and result.reward_valid):
        meta["exception"] = "CancelledError"
        status = "error"
    elif error := result.exception_info:
        meta["exception"] = error.exception_type
        status = "timeout" if error.exception_type == "AgentTimeoutError" else "error"
    else:
        status = meta["artifact"] if result.reward_valid else "error"
    elapsed = meta.get("seconds", meta.get("timeout_seconds"))
    timing = result.agent_execution
    if elapsed is None and timing and timing.finished_at:
        elapsed = (timing.finished_at - timing.started_at).total_seconds()
    cost = agent.cost_usd if agent else None
    if cost is None and meta.get("exception") == "CancelledError":
        cost = meta.get("partial_cost_usd")
    return status, elapsed, cost, result.task_checksum, meta


async def main():
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument(
        "--resume", type=int, help="Continue a stopped run with identical settings"
    )
    parser.add_argument("--baseline", type=Path)
    parser.add_argument("--candidate", type=Path)
    parser.add_argument(
        "--models", nargs="+", default=SUITE.get("models", ["gpt-6.1-terra"])
    )
    parser.add_argument(
        "--configs",
        nargs="+",
        type=Path,
        help=f"Suite-relative TOML files, reference first (default: {DEFAULT_CONFIG})",
    )
    parser.add_argument(
        "--env",
        action="append",
        default=[],
        metavar="NAME",
        help="Host variable with the OpenAI API key (for example, OPENAI_API_KEY)"
        if LOCAL
        else "Pass this variable to SEN only (repeatable)",
    )
    parser.add_argument(
        "--rates", nargs=4, type=float, metavar=("INPUT", "CACHED", "WRITE", "OUTPUT")
    )
    parser.add_argument("--timeout", type=int)
    parser.add_argument("--jobs", type=int, default=1)
    parser.add_argument(
        "--repeats",
        type=int,
        default=SUITE.get("repeats", 1),
        help="Paired attempts per task",
    )
    parser.add_argument(
        "--check", action="store_true", help="Run Harbor nop and oracle instead of SEN"
    )
    parser.add_argument(
        "--tasks",
        nargs="+",
        default=LOCAL or ["public", "private"],
        help="Task or group names from the suite manifest",
    )
    parser.add_argument(
        "--oauth", action="store_true", help="Use Codex ChatGPT login (default)"
    )
    if LOCAL:
        parser.add_argument("--prepare", action="store_true")
    args = parser.parse_args()
    explicit_auth = args.env or os.getenv("SEN_EVAL_AUTH")
    if args.oauth and explicit_auth:
        parser.error("do not combine --oauth with --env or SEN_EVAL_AUTH")
    args.oauth = not (args.check or explicit_auth)
    if args.oauth and args.rates:
        parser.error("--rates requires API inference")
    preparation = {}
    if LOCAL:
        from offline import prepared

        if args.check and args.configs:
            parser.error("--check runs controls without SEN; omit --configs")
        preparation = prepared(LOCAL, args.prepare)
        if args.prepare:
            return

    if args.check and "repeats" in SUITE:
        args.repeats = 1
    # An explicit deadline replaces the per-task deadlines of the suite.
    args.timeouts = {}
    if args.timeout is None:
        args.timeouts = SUITE.get("timeouts", {})
        args.timeout = SUITE.get("timeout", 180)
    if min(args.timeout, args.jobs, args.repeats, *args.timeouts.values()) < 1:
        parser.error("timeout, jobs and repeats must be positive")
    if args.rates and len(args.models) > 1:
        parser.error("set per-model rates in infra/models.toml instead")
    variants = agents(args, parser)
    directory = ROOT / "results" / str(args.resume or time.time_ns())
    plan = directory / "plan.json"
    settings = json.dumps(
        {
            **({"preparation": preparation} if LOCAL else {}),
            "suite": SUITE,
            # Do not mix earlier prompts with deadline-aware attempts on resume.
            "prompt_timeout_seconds": None if args.check else args.timeout,
            **({"timeouts": args.timeouts} if args.timeouts else {}),
            "oauth": args.oauth,
            "tasks": args.tasks,
            "jobs": args.jobs,
            "repeats": args.repeats,
            "variants": [v.model_dump(mode="json") for v in variants],
        },
        sort_keys=True,
    )
    if args.resume:
        if not plan.is_file() or plan.read_text() != settings:
            parser.error("missing run or changed settings; repeat the original options")
    else:
        directory.mkdir(parents=True)
    # Lock only this run. Other runs can still share the database.
    with plan.open("r" if args.resume else "x") as handle:
        try:
            fcntl.flock(handle, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            parser.error(f"run {directory.name} is already active")
        tasks = tasks_for_run(args.tasks, directory, parser)
        print(directory, flush=True)
        if not LOCAL:
            remote = [t.get_task_id() for t in tasks.values() if t.is_package_task()]
            if remote:
                await TaskClient().download_tasks(remote)
        if not args.resume:
            handle.write(settings)
            handle.flush()
        await run_trials(directory, tasks, variants, args, preparation)


async def run_trials(directory, tasks, variants, args, preparation):
    login, expires = codex_login() if args.oauth else (None, None)
    slots = dict.fromkeys(schedule(tasks, len(variants), args.repeats, directory.name))
    receipts = directory / "attempts"
    receipts.mkdir(exist_ok=True)
    previous = []

    def finalize_attempt(path, slot, result=None, *, failure=None, cancelled=False):
        name, _, _, i = slot
        trial_dir = directory / path.stem
        rejected = []
        if not args.check:
            env = variants[i].kwargs["env_names"].values()
            secrets = credential_values((os.environ[k] for k in env), login)
            try:
                rejected.extend(credential_artifacts(trial_dir, secrets))
            except OSError as exc:
                failure = type(exc).__name__
        if rejected:
            failure = "CredentialInArtifact"
        elif not failure and result is None:
            # Recover a Harbor result written before the runner could save its receipt.
            try:
                raw = json.loads((trial_dir / "result.json").read_bytes())
                result = TrialResult.model_validate(raw)
            except (FileNotFoundError, json.JSONDecodeError, UnicodeDecodeError):
                failure = "interrupted"
            except ValueError as exc:
                failure = type(exc).__name__
            else:
                if result.trial_name != path.stem:
                    raise SystemExit(f"Mismatched trial result: {trial_dir}")
                if not result.finished_at:
                    failure = "interrupted"
        if not failure:
            try:
                summary = outcome(result, name, trial_dir, cancelled=cancelled)
            except Exception as exc:  # noqa: BLE001 - isolate grading failures by trial
                failure = type(exc).__name__
        if failure:
            summary = "error", None, None, None, {"exception": failure}
        # Rejection must survive deletion of the evidence that triggered it.
        write_receipt(path, {"slot": slot, "summary": summary})
        for artifact in rejected:
            artifact.unlink(missing_ok=True)
        return attempt(slot, path.stem, summary)

    def agent_for(name, i):
        agent, timeout = variants[i], args.timeouts.get(name)
        if timeout is None:
            return agent
        if args.check:
            return agent.model_copy(update={"override_timeout_sec": timeout})
        return agent.model_copy(
            update={
                "override_timeout_sec": timeout + 5,
                "kwargs": agent.kwargs | {"timeout": timeout},
            }
        )

    def attempt(slot, trial_name, summary):
        name, repeat, position, i = slot
        status, elapsed, cost, checksum, meta = summary
        return dict(
            run=directory.name,
            task=name,
            repeat=repeat,
            position=position,
            variant=i,
            settings=agent_for(name, i).model_dump_json(),
            trial=trial_name,
            status=status,
            seconds=elapsed,
            cost=cost,
            checksum=checksum,
            metadata=meta,
            added=meta.get("added"),
            complexity=meta.get("complexity"),
        )

    deferred = False

    def publish(rows, *, timeout=0):
        # Wait for a database lock only after all the workers have stopped.
        nonlocal deferred
        if deferred and not timeout:
            return
        try:
            index(directory, rows, timeout=timeout)
            deferred = False
        except sqlite3.Error as exc:
            deferred = True
            print(
                f"Deferred SQLite indexing: {exc}. Resume run {directory.name}",
                flush=True,
            )

    if args.resume:
        paths = {path.stem: path for path in receipts.glob("*.json")}
        for trial_dir in directory.iterdir():
            if trial_dir.name not in paths and (
                (trial_dir / "config.json").is_file()
                or (trial_dir / "result.json").is_file()
            ):
                raise SystemExit(f"Missing slot receipt for {trial_dir}")
        for path in paths.values():
            receipt = json.loads(path.read_text())
            slot = tuple(receipt["slot"])
            if slot not in slots:
                raise SystemExit(f"Trial receipt does not match the run plan: {path}")
            row = (
                attempt(slot, path.stem, receipt["summary"])
                if "summary" in receipt
                else finalize_attempt(path, slot)
            )
            if row["status"] == "error":
                previous.append(row)
            elif slots[slot] is not None:
                raise SystemExit(f"Multiple completed trials for {slot}")
            else:
                slots[slot] = row
        publish(filter(None, slots.values()))

    limit = asyncio.Semaphore(args.jobs)
    expired = False

    async def execute(slot):
        nonlocal expired
        name, repeat, _, i = slot
        async with limit:
            agent = agent_for(name, i)
            if (
                expires is not None
                and expires <= time.time() + agent.override_timeout_sec
            ):
                expired = True
                return
            config = TrialConfig(task=tasks[name], trials_dir=directory, agent=agent)
            if LOCAL:
                config.environment.import_path = "offline:OfflineDocker"
                config.environment.kwargs["image_ids"] = preparation["images"]
            path = receipts / f"{config.trial_name}.json"
            write_receipt(path, {"slot": slot})
            result = failure = cancelled = None
            try:
                trial = await Trial.create(config)
                if not args.check:
                    trial.agent.login = login
                    trial.add_hook(TrialEvent.AGENT_END, trial.agent.collect)
                try:
                    result = await trial.run()
                except asyncio.CancelledError as exc:
                    # Cancellation can interrupt Harbor before it saves accrued usage.
                    cancelled = exc
                    result = trial.result
            except Exception as exc:  # noqa: BLE001 - isolate Harbor failures by trial
                failure = type(exc).__name__
                if args.check:
                    print(str(exc)[:500], flush=True)
            row = finalize_attempt(
                path, slot, result, failure=failure, cancelled=cancelled is not None
            )
            slots[slot] = row
            publish([row])
            if reason := row["metadata"].get("exception"):
                print(name, i, reason, flush=True)
            print(name, repeat, i, row["status"], flush=True)
            if cancelled is not None:
                raise cancelled

    # Join all workers before releasing the run lock, including on failure.
    try:
        async with asyncio.TaskGroup() as group:
            for slot in slots:
                if slots[slot] is None:
                    group.create_task(execute(slot))
    finally:
        if deferred:
            publish(filter(None, slots.values()), timeout=5)
    if None in slots.values():
        reason = "Login expiring. Sign in again." if expired else "Interrupted trials."
        raise SystemExit(f"{reason} Repeat with --resume {directory.name}")
    rows = sorted(slots.values(), key=lambda r: (r["task"], r["repeat"], r["variant"]))
    checksums = {}
    for row in rows:
        name, checksum = row["task"], row["checksum"]
        if checksum and checksums.setdefault(name, checksum) != checksum:
            raise SystemExit(f"Task changed during comparison: {name}")
    incomplete = report(directory, rows, previous)
    if deferred:
        raise SystemExit(
            f"Results saved but not indexed. Repeat with --resume {directory.name}"
        )
    if incomplete or (
        args.check and any(r["status"] != ("fail", "pass")[r["variant"]] for r in rows)
    ):
        raise SystemExit(1)


if __name__ == "__main__":
    os.umask(0o077)
    asyncio.run(main())
