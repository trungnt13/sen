import argparse
import asyncio
import json
import os
import shutil
import subprocess
import time
import tomllib
from contextlib import nullcontext
from pathlib import Path


async def session(
    index, sandbox, raw, binary, *, source_home=None, turns=0, children=0, barrier=None
):
    d = raw.parent / f"session-{index}"
    d.mkdir(mode=0o700)
    h = d / "home"
    h.mkdir(mode=0o700)
    tmp = d / "tmp"
    tmp.mkdir(mode=0o700)
    w = d / "work"
    shutil.copytree(Path(__file__).resolve().parent / "fixture", w)
    (w / "checks.py.in").rename(w / "test_eventlog.py")
    live = source_home is not None
    provider = "codex-validation" if live else "offline"
    provider_key = f"model_providers.{provider}"
    flags = {
        "model": "gpt-6-luna" if live else "offline",
        "system1.enabled": False,
        "model_provider": provider,
        "sqlite_home": str(h / "sqlite"),
        "log_dir": str(h / "log"),
        "diagnostic_log_capture": False,
        f"{provider_key}.name": "OpenAI" if live else "local",
        f"{provider_key}.request_max_retries": 0,
        f"{provider_key}.stream_max_retries": 0,
    }
    if live:
        shutil.copy2(source_home / "config.toml", h / "config.toml")
        if (source_home / "agent-roles").is_dir():
            shutil.copytree(source_home / "agent-roles", h / "agent-roles")
        for name in ["auth.json", "models_cache.json"]:
            shutil.copy2(source_home / name, h / name)
            (h / name).chmod(0o600)
        flags.update(
            {
                "model_reasoning_effort": "low",
                "model_context_window": 65536,
                "service_tier": "default",
                "notify": [],
                "model_catalog_json": str(raw.parent / "cheap-model-catalog.json"),
                "subagent_model_list": ["gpt-6-luna"],
                "subagent_tools.collaboration": False,
                "features.multi_agent_v2.max_concurrent_threads_per_session": children
                + 1,
                "features.multi_agent_v2.default_wait_timeout_ms": 30000,
                "features.multi_agent_v2.max_wait_timeout_ms": 30000,
                f"{provider_key}.requires_openai_auth": True,
                f"{provider_key}.supports_websockets": True,
            }
        )
        env = os.environ.copy()
        for k in [
            "CODEX_SQLITE_HOME",
            "JEV_API_KEY",
            "DECISION_API_KEY",
            "RUST_LOG",
            "CODEX_DIAGNOSTIC_LOG_CAPTURE",
        ]:
            env.pop(k, None)
        workflow = nullcontext((None, list(live_prompts(index, turns, children, w))))
    else:
        from scripted import scripted_workflow

        flags.update(
            {
                "check_for_update_on_startup": False,
                "features.code_mode": True,
                "features.code_mode_only": True,
                "features.code_mode_prewarm": True,
                "features.plugins": False,
                "features.shell_snapshot": False,
                "features.apps": False,
                "web_search": "disabled",
                "project_root_markers": [],
                f"{provider_key}.wire_api": "responses",
                f"{provider_key}.supports_websockets": False,
            }
        )
        env = {"HOME": str(h), "PATH": os.defpath}
        workflow = scripted_workflow(w)
    env.update(
        CODEX_HOME=str(h),
        TMPDIR=str(tmp),
        LLVM_PROFILE_FILE=str(raw / f"s{index}-%m-%p.profraw"),
    )
    args = [
        *sandbox,
        "--bind",
        str(d),
        str(d),
        "--bind",
        str(raw),
        str(raw),
        "--",
        str(binary),
        "--no-daemon",
    ]
    with workflow as (base_url, prompts):
        if base_url is not None:
            flags[f"{provider_key}.base_url"] = base_url
            flags["chatgpt_base_url"] = base_url.removesuffix("/v1")
        for k, v in flags.items():
            args += ["-c", f"{k}={json.dumps(v)}"]
        args += ["app-server", "--listen", "stdio://"]
        await run_app_server(index, d, w, args, env, flags, prompts, children, barrier)


async def run_app_server(index, d, w, args, env, flags, prompts, children, barrier):
    log = (d / "rpc.jsonl").open("w")
    err = (d / "stderr.log").open("w")
    p = await asyncio.create_subprocess_exec(
        *args,
        cwd=w,
        env=env,
        stdin=asyncio.subprocess.PIPE,
        stdout=asyncio.subprocess.PIPE,
        stderr=err,
        limit=16 * 1024 * 1024,
    )
    pending = {}
    done = {}
    counter = 0

    async def read():
        while line := await p.stdout.readline():
            x = json.loads(line)
            if x.get("id") in pending:
                future, method = pending.pop(x["id"])
                future.set_result(x)
                if method == "config/read":
                    continue  # The effective user config may contain credentials.
            log.write(json.dumps({"time": time.time(), "event": x}) + "\n")
            log.flush()
            if x.get("method") == "turn/completed":
                key = x["params"]["threadId"]
                done.setdefault(key, asyncio.Queue()).put_nowait(x)

    async def rpc(method, params):
        nonlocal counter
        counter += 1
        f = asyncio.get_running_loop().create_future()
        pending[counter] = (f, method)
        p.stdin.write(
            (
                json.dumps({"id": counter, "method": method, "params": params}) + "\n"
            ).encode()
        )
        await p.stdin.drain()
        x = await asyncio.wait_for(f, 90)
        if "error" in x:
            if method == "config/read":
                raise RuntimeError(
                    "Unable to verify isolated paths and disabled diagnostic log capture"
                )
            raise RuntimeError(x)
        return x["result"]

    reader = asyncio.create_task(read())
    try:
        await rpc(
            "initialize",
            {
                "clientInfo": {"name": "parallel-pgo", "version": "1"},
                "capabilities": {"experimentalApi": True},
            },
        )
        p.stdin.write(b'{"method":"initialized"}\n')
        effective = (await rpc("config/read", {"cwd": str(w)}))["config"]
        for key in ("sqlite_home", "log_dir"):
            if effective.get(key) != flags[key]:
                raise RuntimeError(
                    f"Training requires the session-local {key}; check managed settings"
                )
        if effective.get("diagnostic_log_capture") is not False:
            raise RuntimeError("Training requires diagnostic_log_capture=false")
        if barrier is not None:
            active_limit = (
                effective.get("features", {})
                .get("multi_agent_v2", {})
                .get("max_concurrent_threads_per_session")
            )
            if active_limit != children + 1:
                raise RuntimeError(
                    "Training needs one active thread for the root and each child"
                )
        elif effective.get("model_provider") != flags["model_provider"]:
            raise RuntimeError("Scripted training requires the local provider")
        thread = (
            await rpc(
                "thread/start",
                {
                    "cwd": str(w),
                    "model": flags["model"],
                    "modelProvider": flags["model_provider"],
                    "approvalPolicy": "never",
                    "sandbox": "danger-full-access",
                },
            )
        )["thread"]["id"]
        if barrier is not None:
            await barrier.wait()
        for turn, prompt in enumerate(prompts, 1):
            (d / f"prompt-{turn:02}.txt").write_text(prompt)
            await rpc(
                "turn/start",
                {"threadId": thread, "input": [{"type": "text", "text": prompt}]},
            )
            event = await asyncio.wait_for(
                done.setdefault(thread, asyncio.Queue()).get(), 900
            )
            status = event["params"]["turn"]["status"]
            if status != "completed":
                raise RuntimeError(
                    f"Session {index} turn {turn} ended with status {status}"
                )
            (d / "progress.json").write_text(
                json.dumps(
                    {
                        "thread": thread,
                        "completed_turns": turn,
                        "requested_turns": len(prompts),
                        "children": children,
                    }
                )
            )
            print(index, turn, "completed", flush=True)
    finally:
        p.stdin.close()
        await asyncio.wait_for(p.wait(), 45)
        await reader
        log.close()
        err.close()
    if p.returncode:
        raise RuntimeError(
            f"Session {index} app-server exited with status {p.returncode}"
        )


def live_prompts(index, turns, children, w):
    for turn in range(1, turns + 1):
        prompt = f"Isolated coding exercise, session {index}, user turn {turn}/{turns}. Work only in {w}. Preserve sorted JSON output. "
        if turn in [1, (turns + 1) // 2, turns]:
            prompt += (
                f"Start this wave before doing your own work. Spawn exactly {children} "
                "new default-role subagents, using gpt-6-luna, low effort and fork_turns none. "
                f"Allocate each one slot 1 to {children}, with distinct task_names "
                f"wave{turn}_1 through wave{turn}_{children}. In every child prompt include: "
                f"'Your first action is to run python3 pgo_wave.py {turn} SLOT {children}, "
                "replacing SLOT with your assigned integer. Wait for its exit if the shell "
                "returns a running session. After it succeeds, perform "
                "your assigned read-only audit and report the result.' Give each slot a "
                "different bounded, useful audit of this fixture or prior scenarios. "
                "Spawn all slots before waiting. Collect a completed result from every "
                "child via list_agents/wait_agent (up to 30000 ms per wait) before proceeding, even if a wait "
                "returns only some results. Do not interrupt children, use direct messaging, "
                "send followups, or ask children to spawn agents or edit the fixture. "
            )
        else:
            prompt += "Do not spawn agents this turn; the next parallel audit batch is scheduled later in this session. "
        if turn == 1:
            prompt += "Inspect source and existing tests. You own edits: fix read_events to skip blank lines while preserving JSON errors, summarize to ignore missing/invalid/negative/bool durations and missing/empty names. Run unittest and cli sample. "
        elif turn == 2:
            prompt += "Recall the original output-format constraint from history, add optional --min-ms CLI filtering of totals, demonstrate default and threshold 5. Run unittest. "
        else:
            prompt += (
                f"Create scenario-{turn}.jsonl with varied valid data. In one Code Mode cell, read the JSONL "
                "and run cli.py on it with and without --min-ms 5 in parallel. In JavaScript, parse the rows, "
                "sum durations by tool, then filter those totals at >= 5. Parse both CLI outputs as JSON and "
                "compare their keys and values against the respective expected totals. "
                "Emit a compact pass or the mismatches, not the raw rows. Run unittest and relate one "
                "result to previous turns without changing default behavior. "
            )
        prompt += "Batch shell checks in one code-mode execution where practical; keep tool outputs short. Final answer below 80 words; finish TURN_OK only after checks pass."
        yield prompt


async def monitor(root):
    started = time.monotonic()
    while True:
        await asyncio.sleep(1)
        count = inputs = outputs = 0
        for f in root.rglob("rollout-*.jsonl"):
            last = None
            seen = set()
            for line in f.read_text().splitlines():
                try:
                    x = json.loads(line)
                except json.JSONDecodeError:
                    continue
                v = x.get("payload", {})
                if v.get("type") == "token_count" and v.get("info"):
                    last = v["info"]["total_token_usage"]
                    key = (last["input_tokens"], last["output_tokens"])
                    if key != (0, 0):
                        seen.add(key)
            count += len(seen)
            if last:
                inputs += last["input_tokens"]
                outputs += last["output_tokens"]
        (root / "usage.json").write_text(
            json.dumps(
                {
                    "completions": count,
                    "input": inputs,
                    "output": outputs,
                    "api_equivalent_usd": inputs * 0.1 / 1e6 + outputs * 0.5 / 1e6,
                }
            )
        )
        if (
            count >= 890
            or inputs >= 100_000_000
            or outputs >= 245_000
            or inputs * 0.1 / 1e6 + outputs * 0.5 / 1e6 >= 4.9
            or time.monotonic() - started >= 3600
        ):
            raise RuntimeError("Budget/time boundary; stop all sessions")


async def train(root, binary, *, live):
    bwrap = shutil.which("bwrap")
    if not bwrap:
        raise RuntimeError("PGO training requires bubblewrap (bwrap) on Linux")
    # Managed paths can override -c before app-server accepts config/read.
    sandbox = [
        bwrap,
        "--die-with-parent",
        "--unshare-pid",
        "--ro-bind",
        "/",
        "/",
        "--dev",
        "/dev",
        "--proc",
        "/proc",
    ]
    try:
        subprocess.run([*sandbox, "--", "/bin/true"], env={}, check=True, timeout=10)
    except (OSError, subprocess.SubprocessError) as error:
        raise RuntimeError(
            "PGO training requires working bubblewrap mount and PID namespaces"
        ) from error
    raw = root / "profiles"
    raw.mkdir(mode=0o700)
    if not live:
        await session(1, sandbox, raw, binary)
        return

    source_home = Path(os.environ["CODEX_HOME"]).resolve()
    config = (source_home / "config.toml").read_text()
    (root / "requested-features.json").write_text(
        json.dumps(tomllib.loads(config)["features"])
    )
    cache = json.loads((source_home / "models_cache.json").read_text())
    luna = next(m for m in cache["models"] if m["slug"] == "gpt-6-luna")
    (root / "cheap-model-catalog.json").write_text(json.dumps({"models": [luna]}))

    live_sessions = [(10, 4), (15, 3), (20, 2)]
    barrier = asyncio.Barrier(len(live_sessions))
    tasks = [
        asyncio.create_task(
            session(
                index,
                sandbox,
                raw,
                binary,
                source_home=source_home,
                turns=turns,
                children=children,
                barrier=barrier,
            )
        )
        for index, (turns, children) in enumerate(live_sessions, 1)
    ]
    m = asyncio.create_task(monitor(root))
    all_sessions = asyncio.gather(*tasks)
    finished, _ = await asyncio.wait(
        [all_sessions, m], return_when=asyncio.FIRST_COMPLETED
    )
    try:
        for f in finished:
            await f
    finally:
        m.cancel()
        for t in tasks:
            t.cancel()
        await asyncio.gather(*tasks, return_exceptions=True)


def main():
    parser = argparse.ArgumentParser(
        description="Collect PGO counters with one local scripted workflow by default.",
        epilog="Set PGO_INSTRUMENTED_BIN and PGO_TRAINING_DIR before collecting.",
    )
    parser.add_argument(
        "--live",
        action="store_true",
        help="Run the full live workload using CODEX_HOME",
    )
    args = parser.parse_args()
    root = Path(os.environ["PGO_TRAINING_DIR"]).resolve()
    binary = Path(os.environ["PGO_INSTRUMENTED_BIN"]).resolve()
    root.mkdir(mode=0o700, parents=True, exist_ok=True)
    if root.stat().st_mode & 0o077:
        raise PermissionError("Training directory must be private (0700)")
    if any(root.iterdir()):
        raise ValueError("Training directory must be empty")
    asyncio.run(train(root, binary, live=args.live))


if __name__ == "__main__":
    main()
