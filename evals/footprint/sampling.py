"""Trace the stdio app-server with a warm WebSocket and a long Code Mode turn."""

import asyncio
import json
import os
import sys
from pathlib import Path

from aiohttp import web
from run import Record, Rpc, child

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts/pgo/workload"))
from scripts import Author, Project
from server import Provider, Thread


def converse(package, prefix, root, prompt):
    env = {
        "HOME": str(root),
        "CODEX_HOME": str(root),
        "PATH": os.defpath,
        "LANG": "C.UTF-8",
    }
    cmd = [*prefix, package / "bin/codex", "app-server"]
    with child(cmd, cwd=root, env=env, stderr=sys.stderr) as proc:
        rpc = Rpc(proc, Record(measured=False))
        rpc.call(
            "initialize",
            {
                "clientInfo": {"name": "sampling", "version": "1"},
                "capabilities": {"experimentalApi": True},
            },
        )
        rpc.send({"method": "initialized"})
        thread = rpc.call(
            "thread/start",
            {
                "cwd": str(root),
                "sandbox": "danger-full-access",
                "approvalPolicy": "never",
            },
        )["thread"]["id"]
        rpc.turn(thread, "[[pgo:sampling:0]] hello")
        rpc.turn(thread, f"[[pgo:sampling:1]] {prompt}")
        rpc.finish()


async def sampling(package, prefix):
    root = Path.cwd() / "work"
    root.mkdir()
    project = Project(root)
    author = Author(project, "sampling")
    steps = []
    for i in range(20):
        marker = author.token()
        cmd = f"head -c 3500 logs/run_{i % 12}.log && echo {marker}"
        steps.append(
            author.cell(
                f"// {project.prose(300)[:1400]}\n"
                f"const r = await tools.exec_command({{cmd: {json.dumps(cmd)}, login: false}});\n"
                "text(r.output);",
                expect=marker,
            )
        )
    thread = Thread(author.name, [author.turn(1), author.turn(len(steps) + 1, steps)])
    provider = Provider([thread])
    runner = web.AppRunner(provider.app(), access_log=None)
    await runner.setup()
    try:
        await web.TCPSite(runner, "127.0.0.1", 0).start()
        (root / "config.toml").write_text(f"""
model = "gpt-6.2-sol"
model_provider = "fixture"
model_reasoning_effort = "low"
web_search = "disabled"
check_for_update_on_startup = false
analytics.enabled = false
feedback.enabled = false
features.memories = false
features.plugins = false
features.apps = false
[model_providers.fixture]
name = "Offline fixture"
base_url = "http://127.0.0.1:{runner.addresses[0][1]}/v1"
wire_api = "responses"
supports_websockets = true
request_max_retries = 0
stream_max_retries = 0
""")
        await asyncio.to_thread(
            converse, package, prefix, root, project.prose(60000)[:300000]
        )
        assert not provider.errors, provider.errors[:3]
        assert thread.done == 2, thread.done
    finally:
        await runner.cleanup()


if __name__ == "__main__":
    if not __debug__:
        sys.exit("Run without -O so the fixture checks are enabled")
    asyncio.run(sampling(Path(sys.argv[1]), sys.argv[2:]))
