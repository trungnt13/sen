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

from harbor.models.trial.config import AgentConfig, TaskConfig, TrialConfig
from harbor.trial.hooks import TrialEvent
from harbor.trial.trial import Trial
from report import report
from sen import system1_enabled

ROOT = Path(__file__).resolve().parent
SUITE = tomllib.loads((ROOT / "tasks.toml").read_text())


def digest(path):
    with path.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def agents(args, parser):
    if args.check:
        return [
            AgentConfig(name=name, override_timeout_sec=args.timeout)
            for name in ("nop", "oracle")
        ]
    if not (args.env or args.configs or os.getenv("SEN_EVAL_AUTH")):
        parser.error(
            "provide --env NAME, --configs or SEN_EVAL_AUTH; no ambient SEN login"
        )
    if args.baseline and not args.candidate:
        parser.error("--baseline needs --candidate")
    configs = args.configs or [ROOT / "fixed-high.toml"]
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
        profiles.append((str(config.resolve()), hashlib.sha256(raw).hexdigest()))
    return [
        AgentConfig(
            import_path="sen:Sen",
            model_name=model,
            skip_model_parsing=True,
            override_timeout_sec=args.timeout,
            kwargs={
                "binary": cli,
                "hashes": hashes,
                "config": config,
                "config_hash": config_hash,
                "env_names": args.env,
                "rates": args.rates or SUITE["rates"].get(model),
            },
        )
        for (cli, hashes), (config, config_hash), model in product(
            builds, profiles, args.models
        )
    ]


def tasks_for_run(selection, directory, parser):
    public = SUITE["public"]
    private = SUITE["private"]["tasks"]
    groups = {"public": public, "private": private, **SUITE["groups"]}
    names = dict.fromkeys(name for key in selection for name in groups.get(key, [key]))
    tasks = {}
    for name in names:
        if name in public:
            package, rev = public[name].split("@")
            tasks[name] = TaskConfig(name=package, ref=rev)
        elif name in private:
            # Freeze one standalone Harbor task for all variants and repeats.
            path = directory / "tasks" / name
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
    elapsed = meta.get("seconds")
    timing = result.agent_execution
    if elapsed is None and timing and timing.finished_at:
        elapsed = (timing.finished_at - timing.started_at).total_seconds()
    return status, elapsed, agent.cost_usd if agent else None, meta


async def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--baseline", type=Path)
    parser.add_argument("--candidate", type=Path)
    parser.add_argument("--models", nargs="+", default=["gpt-6.1-terra"])
    parser.add_argument("--configs", nargs="+", type=Path)
    parser.add_argument(
        "--env",
        action="append",
        default=[],
        metavar="NAME",
        help="Pass this variable to SEN only (repeatable)",
    )
    parser.add_argument(
        "--rates", nargs=4, type=float, metavar=("INPUT", "CACHED", "WRITE", "OUTPUT")
    )
    parser.add_argument("--timeout", type=int, default=180)
    parser.add_argument("--jobs", type=int, default=1)
    parser.add_argument(
        "--repeats", type=int, default=1, help="Paired attempts per task"
    )
    parser.add_argument(
        "--check", action="store_true", help="Run Harbor nop and oracle instead of SEN"
    )
    parser.add_argument(
        "--tasks",
        nargs="+",
        default=["public", "private"],
        help="Names from tasks.toml, public, private or quick",
    )
    args = parser.parse_args()
    if min(args.timeout, args.jobs, args.repeats) < 1:
        parser.error("timeout, jobs and repeats must be positive")
    if args.rates and len(args.models) > 1:
        parser.error("set per-model rates in tasks.toml instead")
    variants = agents(args, parser)
    directory = ROOT / "results" / str(time.time_ns())
    directory.mkdir(parents=True)
    tasks = tasks_for_run(args.tasks, directory, parser)
    print(directory, flush=True)
    limit = asyncio.Semaphore(args.jobs)
    db = sqlite3.connect(directory.parent / "evals.db")
    db.execute("""CREATE TABLE IF NOT EXISTS attempts (
        run TEXT, task TEXT, variant INTEGER, settings TEXT, status TEXT,
        seconds REAL, cost REAL, added INTEGER, complexity INTEGER,
        checksum TEXT, trial TEXT, repeat INTEGER, position INTEGER, metadata TEXT,
        PRIMARY KEY(run,task,repeat,variant))""")

    async def execute(name, repeat, position, i):
        async with limit:
            config = TrialConfig(
                task=tasks[name], trials_dir=directory, agent=variants[i]
            )
            checksum = None
            try:
                trial = await Trial.create(config)
                if not args.check:
                    trial.add_hook(TrialEvent.AGENT_END, trial.agent.collect)
                result = await trial.run()
                checksum = result.task_checksum
                status, elapsed, cost, meta = outcome(result)
                if error := result.exception_info:
                    print(name, i, error.exception_type, flush=True)
            except Exception as exc:  # noqa: BLE001 - record the error without losing the batch
                print(name, i, type(exc).__name__, flush=True)
                status, elapsed, cost, meta = "error", None, None, {}
            print(name, repeat, i, status, flush=True)
            with db:
                db.execute(
                    "INSERT INTO attempts VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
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
