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
    if not (args.env or any(args.configs) or os.getenv("SEN_EVAL_AUTH")):
        parser.error(
            "provide --env NAME, --configs or SEN_EVAL_AUTH; no ambient SEN login"
        )
    if args.baseline and not args.candidate:
        parser.error("--baseline needs --candidate")
    if sum([bool(args.baseline), len(args.models) > 1, len(args.configs) > 1]) > 1:
        parser.error("vary one axis at a time: binary, model or config")
    binaries = [args.candidate or shutil.which("codex")]
    if args.baseline:
        binaries.insert(0, args.baseline)
    for name in args.env:
        if not name.isidentifier() or not name.isascii() or name not in os.environ:
            parser.error(f"invalid or missing environment variable: {name}")
    result = []
    for binary in binaries:
        if not binary:
            parser.error("pass --candidate or put codex on PATH")
        cli = Path(binary).resolve(strict=True)
        helper = cli.with_name(cli.name + "-code-mode-host")
        hashes = [digest(cli), digest(helper)]
        for config in args.configs:
            if config:
                cfg = tomllib.loads(config.read_text())
                if system1_enabled(cfg) and not cfg.get("diagnostic_log_capture"):
                    parser.error(
                        "System1 requires diagnostic_log_capture = true for evaluation"
                    )
            for model in args.models:
                result.append(
                    AgentConfig(
                        import_path="sen:Sen",
                        model_name=model,
                        skip_model_parsing=True,
                        override_timeout_sec=args.timeout,
                        kwargs={
                            "binary": str(cli),
                            "hashes": hashes,
                            "config": str(config.resolve()) if config else None,
                            "config_hash": digest(config) if config else None,
                            "env_names": args.env,
                            "rates": args.rates or SUITE["rates"].get(model),
                        },
                    )
                )
    return result


async def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--baseline", type=Path)
    parser.add_argument("--candidate", type=Path)
    parser.add_argument("--models", nargs="+", default=["gpt-6.1-terra"])
    parser.add_argument("--configs", nargs="+", type=Path, default=[None])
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
    parser.add_argument("--timeout", type=int, default=300)
    parser.add_argument("--jobs", type=int, default=1)
    parser.add_argument(
        "--repeats", type=int, default=1, help="Paired attempts per task"
    )
    parser.add_argument(
        "--check", action="store_true", help="Run Harbor nop and oracle instead of SEN"
    )
    parser.add_argument(
        "--tasks", nargs="+", help="Names from tasks.toml, public, private or quick"
    )
    args = parser.parse_args()
    if min(args.timeout, args.jobs, args.repeats) < 1:
        parser.error("timeout, jobs and repeats must be positive")
    if args.rates and len(args.models) > 1:
        parser.error("set per-model rates in tasks.toml instead")
    public = SUITE["public"]
    private = SUITE["private"]["tasks"]
    groups = {
        "public": list(public),
        "private": private,
        "quick": ["session-window-debug", "tiny-ir-optimizer", "transactional-config"],
    }
    tasks = {}
    for key in args.tasks or ["public", "private"]:
        for name in groups.get(key, [key]):
            if name in public:
                package, rev = public[name].split("@")
                tasks[name] = TaskConfig(name=package, ref=rev)
            elif name in private:
                path = ROOT / "tasks" / name
                if not (path / "task.toml").is_file():
                    parser.error(f"missing task: {path}")
                tasks[name] = TaskConfig(path=path)
            else:
                parser.error(f"unknown task: {name}")
    variants = agents(args, parser)
    directory = ROOT / "results" / str(time.time_ns())
    directory.mkdir(parents=True)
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
            status = "error"
            meta = {}
            elapsed = cost = added = complexity = checksum = None
            try:
                trial = await Trial.create(config)
                if not args.check:
                    trial.add_hook(TrialEvent.AGENT_END, trial.agent.collect)
                result = await trial.run()
                checksum = result.task_checksum
                if result.exception_info:
                    status = (
                        "timeout"
                        if result.exception_info.exception_type == "AgentTimeoutError"
                        else "error"
                    )
                    print(name, i, result.exception_info.exception_type, flush=True)
                elif result.reward_valid:
                    status = (
                        "pass"
                        if result.verifier_result.rewards["reward"] == 1
                        else "fail"
                    )
                if result.agent_result:
                    cost = result.agent_result.cost_usd
                    meta = result.agent_result.metadata or {}
                    added, complexity = meta.get("added"), meta.get("complexity")
                    elapsed = meta.get("seconds")
                if (
                    elapsed is None
                    and (timing := result.agent_execution)
                    and timing.finished_at
                ):
                    elapsed = (timing.finished_at - timing.started_at).total_seconds()
            except Exception as exc:  # noqa: BLE001 - record one failed Harbor trial without losing the batch
                print(name, i, type(exc).__name__, flush=True)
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
                        added,
                        complexity,
                        checksum,
                        config.trial_name,
                        repeat,
                        position,
                        json.dumps(meta),
                    ),
                )

    rng = random.Random(directory.name)
    # Rotate a shuffled variant order for each task so each variant gets
    # every launch position once per complete cycle of repeats.
    orders = {name: rng.sample(range(len(variants)), len(variants)) for name in tasks}
    schedule = []
    for repeat in range(1, args.repeats + 1):
        for name in rng.sample(list(tasks), len(tasks)):
            order = orders[name]
            for position, i in enumerate(order):
                schedule.append(execute(name, repeat, position, i))
            orders[name] = order[1:] + order[:1]
    await asyncio.gather(*schedule)
    db.row_factory = sqlite3.Row
    rows = []
    for row in db.execute(
        "SELECT * FROM attempts WHERE run=? ORDER BY task,repeat,variant",
        (directory.name,),
    ):
        rows.append(dict(row) | {"metadata": json.loads(row["metadata"])})
    db.close()
    for name in tasks:
        if (
            len({r["checksum"] for r in rows if r["task"] == name and r["checksum"]})
            > 1
        ):
            raise SystemExit(f"Task changed during comparison: {name}")
    incomplete = report(directory, rows)
    if incomplete or (
        args.check and any(r["status"] != ("fail", "pass")[r["variant"]] for r in rows)
    ):
        raise SystemExit(1)


if __name__ == "__main__":
    os.umask(0o077)
    asyncio.run(main())
