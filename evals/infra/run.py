"""Compare SEN releases, models or configs on the same Harbor tasks."""

import argparse
import asyncio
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

from audit import Credentials, scrub_payloads
from grades import verifier_checks
from harbor.models.trial.config import AgentConfig, TaskConfig, TrialConfig
from harbor.tasks.client import TaskClient
from harbor.trial.hooks import TrialEvent
from harbor.trial.trial import Trial
from oauth import codex_login
from report import report
from sen import system1_enabled

ROOT = Path.cwd()
RATES = tomllib.loads(Path(__file__).with_name("models.toml").read_text())
SUITE = tomllib.loads((ROOT / "tasks.toml").read_text())
LOCAL = SUITE.get("local", [])
DEFAULT_CONFIG = SUITE.get("config", "fixed-high.toml")


def digest(path):
    with path.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def agents(args, parser):
    if args.check:
        return [
            AgentConfig(name=name, override_timeout_sec=args.timeout)
            for name in ("nop", "oracle")
        ]
    if LOCAL:
        expected_keys = 0 if args.oauth else 1
        if os.getenv("SEN_EVAL_AUTH") or len(args.env) != expected_keys:
            parser.error("select either --oauth or one --env NAME; unset SEN_EVAL_AUTH")
    elif not (args.env or args.configs or os.getenv("SEN_EVAL_AUTH")):
        parser.error(
            "provide --env NAME, --configs or SEN_EVAL_AUTH; no ambient SEN login"
        )
    if args.baseline and not args.candidate:
        parser.error("--baseline needs --candidate")
    configs = args.configs or [ROOT / DEFAULT_CONFIG]
    if sum([bool(args.baseline), len(args.models) > 1, len(configs) > 1]) > 1:
        parser.error("vary one axis at a time: binary, model or config")
    binaries = [args.candidate or shutil.which("codex")]
    if args.baseline:
        binaries.insert(0, args.baseline)
    builds = []
    for binary in binaries:
        if not binary:
            parser.error("pass --candidate or put codex on PATH")
        cli = Path(binary).resolve(strict=True)
        helper = cli.with_name(cli.name + "-code-mode-host")
        builds.append((str(cli), [digest(cli), digest(helper)]))
    if LOCAL:
        from offline import validate_profile

    profiles = []
    for config in configs:
        try:
            raw = config.read_bytes()
            cfg = tomllib.loads(raw.decode())
            if LOCAL:
                validate_profile(cfg)
        except (OSError, ValueError) as exc:
            parser.error(f"{config}: {exc}")
        if system1_enabled(cfg) and not cfg.get("diagnostic_log_capture"):
            parser.error(
                "System1 requires diagnostic_log_capture = true for evaluation"
            )
        env = args.env
        hosts = SUITE.get("agent_hosts", [])
        if LOCAL and args.oauth:
            env = ["OPENAI_API_KEY"] if system1_enabled(cfg) else []
            hosts = ["chatgpt.com", *hosts] if env else ["chatgpt.com"]
        for name in env:
            if not name.isidentifier() or not name.isascii() or name not in os.environ:
                parser.error(f"invalid or missing environment variable: {name}")
            value = os.environ[name]
            if LOCAL and (not value.strip() or "\n" in value or "\r" in value):
                parser.error("use a nonempty, single-line API key")
        profiles.append(
            (str(config.resolve()), hashlib.sha256(raw).hexdigest(), env, hosts)
        )
    return [
        AgentConfig(
            import_path="sen:Sen",
            model_name=model,
            skip_model_parsing=True,
            model_api_key_name=env[0] if LOCAL and env else None,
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
                "rates": None
                if LOCAL and args.oauth
                else args.rates or RATES.get(model),
                **({"oauth": True} if LOCAL and args.oauth else {}),
            },
        )
        for (cli, hashes), (config, config_hash, env, hosts), model in product(
            builds, profiles, args.models
        )
    ]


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


def outcome(result):
    # A saved artifact may pass grading even when the agent missed the deadline.
    status = "error"
    if error := result.exception_info:
        if error.exception_type == "AgentTimeoutError":
            status = "timeout"
    elif result.reward_valid:
        status = "pass" if result.verifier_result.rewards["reward"] == 1 else "fail"

    agent = result.agent_result
    meta = agent.metadata if agent and agent.metadata else {}
    elapsed = meta.get("seconds", meta.get("timeout_seconds"))
    timing = result.agent_execution
    if elapsed is None and timing and timing.finished_at:
        elapsed = (timing.finished_at - timing.started_at).total_seconds()
    return status, elapsed, agent.cost_usd if agent else None, meta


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
        help="SEN TOML paths relative to the suite directory; first is the reference "
        f"(default: {DEFAULT_CONFIG}). "
        "For multiple configs, select one model and one binary.",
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
    parser.add_argument("--timeout", type=int, default=SUITE.get("timeout", 180))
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
    if LOCAL:
        parser.add_argument("--prepare", action="store_true")
        parser.add_argument(
            "--oauth",
            action="store_true",
            help="Use the Codex ChatGPT login for inference and OPENAI_API_KEY only for System1",
        )
    args = parser.parse_args()
    preparation = {}
    if LOCAL:
        from offline import prepared

        if args.oauth and (args.check or args.prepare or args.rates):
            parser.error(
                "--oauth cannot be combined with --prepare, --check or --rates"
            )
        if args.configs and args.check:
            parser.error("--check runs controls without SEN; omit --configs")
        if args.prepare and (args.check or args.configs):
            parser.error("--prepare must be used alone")
        preparation = prepared(LOCAL, args.prepare)
        if args.prepare:
            return

    if args.check and "repeats" in SUITE:
        args.repeats = 1
    if min(args.timeout, args.jobs, args.repeats) < 1:
        parser.error("timeout, jobs and repeats must be positive")
    if args.rates and len(args.models) > 1:
        parser.error("set per-model rates in infra/models.toml instead")
    variants = agents(args, parser)
    login = expires = None
    if LOCAL and args.oauth:
        try:
            login, expires = codex_login(args.timeout)
        except ValueError as exc:
            parser.error(str(exc))
    directory = ROOT / "results" / str(args.resume or time.time_ns())
    plan = directory / "plan.json"
    settings = json.dumps(
        {
            **({"preparation": preparation} if LOCAL else {}),
            "suite": SUITE,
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
    tasks = tasks_for_run(args.tasks, directory, parser)
    print(directory, flush=True)
    if not LOCAL:
        remote = [t.get_task_id() for t in tasks.values() if t.is_package_task()]
        if remote:
            await TaskClient().download_tasks(remote)
    if not args.resume:
        plan.write_text(settings)
    limit = asyncio.Semaphore(args.jobs)
    db = sqlite3.connect(directory.parent / "evals.db")
    db.execute("""CREATE TABLE IF NOT EXISTS attempts (
        run TEXT, task TEXT, variant INTEGER, settings TEXT, status TEXT,
        seconds REAL, cost REAL, added INTEGER, complexity INTEGER,
        checksum TEXT, trial TEXT, repeat INTEGER, position INTEGER, metadata TEXT,
        PRIMARY KEY(run,task,repeat,variant))""")

    completed = set(
        db.execute(
            "SELECT task,repeat,variant FROM attempts WHERE run=? AND status != 'error'",
            (directory.name,),
        )
    )

    expired = False

    async def execute(name, repeat, position, i):
        nonlocal expired
        if (name, repeat, i) in completed:
            return
        async with limit:
            if expires and expires <= time.time() + args.timeout:
                expired = True
                return
            config = TrialConfig(
                task=tasks[name], trials_dir=directory, agent=variants[i]
            )
            if LOCAL:
                config.environment.import_path = "offline:OfflineDocker"
                config.environment.kwargs.update(
                    image_ids=preparation["images"],
                    expected_hosts=variants[i].extra_allowed_hosts,
                )
            checksum = None
            try:
                trial = await Trial.create(config)
                if not args.check:
                    if LOCAL:
                        key_name = variants[i].model_api_key_name
                        trial.agent.credentials = Credentials(
                            login, os.environ[key_name] if key_name else None
                        )
                    trial.add_hook(TrialEvent.AGENT_END, trial.agent.collect)
                try:
                    result = await trial.run()
                finally:
                    if LOCAL and not args.check:
                        scrub_payloads(trial.paths.trial_dir, trial.agent.credentials)
                checksum = result.task_checksum
                status, elapsed, cost, meta = outcome(result)
                if result.reward_valid and (
                    checks := verifier_checks(
                        name, trial.paths.verifier_dir, result.verifier_result.rewards
                    )
                ):
                    meta = meta | {"checks": checks}
                if error := result.exception_info:
                    print(name, i, error.exception_type, flush=True)
            except Exception as exc:  # noqa: BLE001 - record the error without losing the batch
                print(
                    name,
                    i,
                    type(exc).__name__,
                    str(exc)[:500] if args.check else "",
                    flush=True,
                )
                status, elapsed, cost, meta = "error", None, None, {}
            print(name, repeat, i, status, flush=True)
            with db:
                db.execute(
                    "INSERT OR REPLACE INTO attempts VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
                    (
                        directory.name,
                        name,
                        i,
                        variants[i].model_dump_json(),
                        status,
                        elapsed,
                        cost,
                        meta.get("added"),
                        meta.get("complexity"),
                        checksum,
                        config.trial_name,
                        repeat,
                        position,
                        json.dumps(meta),
                    ),
                )

    trials = schedule(tasks, len(variants), args.repeats, directory.name)
    await asyncio.gather(*(execute(*trial) for trial in trials))
    if expired:
        db.close()
        raise SystemExit(
            f"Codex login is expiring. Sign in again and repeat with --resume {directory.name}"
        )
    db.row_factory = sqlite3.Row
    rows = []
    checksums = {}
    for row in db.execute(
        "SELECT * FROM attempts WHERE run=? ORDER BY task,repeat,variant",
        (directory.name,),
    ):
        name, checksum = row["task"], row["checksum"]
        if checksum and checksums.setdefault(name, checksum) != checksum:
            raise SystemExit(f"Task changed during comparison: {name}")
        rows.append(dict(row) | {"metadata": json.loads(row["metadata"])})
    db.close()
    incomplete = report(directory, rows)
    if incomplete or (
        args.check and any(r["status"] != ("fail", "pass")[r["variant"]] for r in rows)
    ):
        raise SystemExit(1)


if __name__ == "__main__":
    os.umask(0o077)
    asyncio.run(main())
