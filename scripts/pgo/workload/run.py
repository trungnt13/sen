"""Internal driver for evals/footprint/train.py, run inside its private Bubblewrap workspace."""

import asyncio
import json
import os
import shutil
import signal
import ssl
import subprocess
import sys
from pathlib import Path

import zstandard
from aiohttp import ClientSession, UnixConnector, WSMsgType, web
from server import Provider, Thread

from scripts import Author, Project

HERE = Path(__file__).resolve().parent
CODEX_RS = HERE.parents[2] / "codex-rs"
COMPRESSION = {"x-codex-app-server-compression": "zstd-stream-v1"}
MODELS = {"gpt-6.3-astra": 420000, "gpt-6.2-sol": 484000, "gpt-6.1-terra": 420000}


class Rpc:
    """App-server client over a Unix WebSocket with zstd."""

    def __init__(self):
        self.next = 0
        self.replies, self.turns = {}, {}
        self.failure = None

    @classmethod
    async def connect(cls, socket):
        self = cls()
        self.http = ClientSession(connector=UnixConnector(path=str(socket)))
        self.ws = await self.http.ws_connect(
            "http://localhost/", headers=COMPRESSION, max_msg_size=0
        )
        echoed = "x-codex-app-server-compression" in self.ws._response.headers
        assert echoed, "Unexpected app-server compression"
        self.encoder = zstandard.ZstdCompressor(level=-7).compressobj()
        self.decoder = zstandard.ZstdDecompressor().decompressobj()
        self.reader = asyncio.create_task(self.read_socket())
        info = {"name": "Codex Desktop", "title": "Codex Desktop", "version": "1.0.0"}
        await self.call(
            "initialize",
            {"clientInfo": info, "capabilities": {"experimentalApi": True}},
        )
        await self.send({"method": "initialized"})
        return self

    async def read_socket(self):
        async for frame in self.ws:
            if frame.type == WSMsgType.BINARY:
                self.receive(json.loads(self.decoder.decompress(frame.data)))
            elif frame.type == WSMsgType.TEXT:
                self.receive(json.loads(frame.data))

    def receive(self, event):
        if "method" not in event:
            self.replies.pop(event["id"]).set_result(event)
            return
        method, params = event["method"], event.get("params") or {}
        if method == "turn/completed":
            self.turns.setdefault(
                (params["threadId"], params["turn"]["id"]), asyncio.Future()
            ).set_result(params["turn"])
        elif "id" in event:
            self.failure = f"Unexpected server request {method}"

    async def send(self, value):
        data = json.dumps(value)
        packed = self.encoder.compress(data.encode())
        await self.ws.send_bytes(
            packed + self.encoder.flush(zstandard.COMPRESSOBJ_FLUSH_BLOCK)
        )

    async def call(self, method, params):
        self.next += 1
        number = self.next
        reply = self.replies[number] = asyncio.get_running_loop().create_future()
        await self.send({"id": number, "method": method, "params": params})
        result = await asyncio.wait_for(reply, 60)
        if "error" in result:
            raise RuntimeError(f"{method}: {result['error']}")
        return result["result"]

    async def turn(self, thread, prompt):
        params = {"threadId": thread, "input": [{"type": "text", "text": prompt}]}
        turn = (await self.call("turn/start", params))["turn"]["id"]
        done = self.turns.setdefault((thread, turn), asyncio.Future())
        result = await asyncio.wait_for(done, 300)
        assert result["status"] == "completed", result

    async def close(self):
        await self.ws.close()
        await self.http.close()
        await self.reader


class Case:
    """One CLI process with its own home, project and provider."""

    def __init__(self, package, prefix):
        self.package, self.prefix = package, prefix
        self.root = root = Path.cwd()
        self.home, self.work, self.temporary = (
            root / name for name in ("home", "work", "tmp")
        )
        for path in (self.home, self.work, self.temporary):
            path.mkdir()
        self.project = Project(self.work)
        self.threads = []
        self.env = {
            "PATH": os.environ["PATH"],
            "GIT_CONFIG_GLOBAL": os.devnull,
            "GIT_CONFIG_NOSYSTEM": "1",
        }

        def git(*args):
            cmd = [
                "git",
                "-c",
                "user.name=fixture",
                "-c",
                "user.email=fixture@localhost",
            ]
            subprocess.run([*cmd, *args], cwd=self.work, env=self.env, check=True)

        git("init", "--template=", "-q")
        for pattern in ("logs", "src", "."):
            git("add", pattern)
            git("commit", "-q", "--allow-empty", "-m", f"Add {pattern}")

    def script(self, author, turns):
        self.threads.append(Thread(author.name, turns))

    def prompt(self, name, turn):
        return f"[[pgo:{name}:{turn}]] {self.project.prose(25)}"

    async def serve(self):
        self.provider = Provider(self.threads)
        self.runner = web.AppRunner(self.provider.app(), access_log=None)
        await self.runner.setup()
        site = web.TCPSite(self.runner, "127.0.0.1", 0)
        await site.start()
        base = f"http://127.0.0.1:{site._server.sockets[0].getsockname()[1]}"
        self.env = {
            **self.env,
            "HOME": str(self.home),
            "CODEX_HOME": str(self.home),
            "TMPDIR": str(self.temporary),
            "PATH": f"{self.package / 'codex-path'}:{os.environ['PATH']}",
            "LANG": "C.UTF-8",
            "PGO_DUMMY": "fixture",
        }
        # Serve Responses over TLS; System1 uses the plain loopback endpoint.
        create = "openssl req -x509 -newkey rsa:2048 -nodes -days 2"
        for options in (
            "-subj /CN=fixture -keyout ca.key -out ca.pem",
            "-subj /CN=127.0.0.1 -CA ca.pem -CAkey ca.key -keyout server.key "
            "-out server.pem -addext subjectAltName=IP:127.0.0.1 "
            "-addext basicConstraints=critical,CA:FALSE",
        ):
            cmd = (create + " " + options).split()
            subprocess.run(cmd, cwd=self.root, check=True, capture_output=True)
        context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        context.load_cert_chain(self.root / "server.pem", self.root / "server.key")
        secure = web.TCPSite(self.runner, "127.0.0.1", 0, ssl_context=context)
        await secure.start()
        self.env["CODEX_CA_CERTIFICATE"] = str(self.root / "ca.pem")
        config = (HERE / "config.toml").read_text()
        for key, value in (
            ("@LOCAL@", base),
            (
                "@PROVIDER@",
                f"https://127.0.0.1:{secure._server.sockets[0].getsockname()[1]}",
            ),
            ("@HOME@", str(self.home)),
            ("@WORK@", str(self.work)),
            ("@PYTHON@", sys.executable),
            ("@HERE@", str(HERE)),
        ):
            config = config.replace(key, value)
        (self.home / "config.toml").write_text(config)
        shutil.copy(HERE / "reviewer.toml", self.home)
        catalog = json.loads((CODEX_RS / "models-manager/models.json").read_text())
        catalog["models"] = [m for m in catalog["models"] if m["slug"] in MODELS]
        assert len(catalog["models"]) == len(MODELS)
        for model in catalog["models"]:
            model["context_window"] = MODELS[model["slug"]]
            model["supports_experimental_context"] = model["slug"] != "gpt-6.1-terra"
        (self.home / "models.json").write_text(json.dumps(catalog))

    async def app_server(self):
        self.socket = self.root / "app.sock"
        command = [self.package / "bin/codex", "--no-daemon", "app-server"]
        self.process = await asyncio.create_subprocess_exec(
            *self.prefix,
            *command,
            "--listen",
            f"unix://{self.socket}",
            cwd=self.work,
            env=self.env,
            stdin=asyncio.subprocess.DEVNULL,
        )
        for _ in range(1200):
            if self.socket.exists():
                break
            assert self.process.returncode is None, "The app-server stopped early"
            await asyncio.sleep(0.05)
        self.rpc = await Rpc.connect(self.socket)
        return self.rpc

    async def new_thread(self, model="gpt-6.3-astra"):
        return (
            await self.rpc.call("thread/start", {"cwd": str(self.work), "model": model})
        )["thread"]["id"]

    async def stop(self):
        await self.rpc.close()
        self.process.send_signal(signal.SIGTERM)
        code = await asyncio.wait_for(self.process.wait(), 60)
        assert code == 0, f"The app-server exited with {code}"

    def finish(self):
        provider = self.provider
        assert not provider.errors, provider.errors[:3]
        assert not provider.unexpected, sorted(set(provider.unexpected))
        assert not self.rpc.failure, self.rpc.failure
        for thread in provider.threads.values():
            assert thread.done == len(thread.turns), (
                f"{thread.key}: finished {thread.done} of {len(thread.turns)} turns"
            )

    async def close(self):
        if getattr(self, "process", None) and self.process.returncode is None:
            self.process.kill()
            await self.process.wait()
        if hasattr(self, "runner"):
            await self.runner.cleanup()


async def team(case):
    """Two waves of subagents, then three concurrent conversations."""
    astra, sol = "gpt-6.3-astra", "gpt-6.2-sol"
    root, worker, reviewer, left, right, one, two, three, helper, scout = (
        Author(case.project, name)
        for name in "root worker reviewer left right one two three helper scout".split()
    )
    first = root.spawn(
        ("worker", "all", astra, "worker"), ("reviewer", "none", sol, "reviewer")
    )
    second = root.spawn(
        ("left", "none", astra, "worker"), ("right", "none", astra, "worker")
    )
    note = {"path": "checkpoint", "text": "resume the audit"}
    reset = [
        root.tool("write_file", note, "memo", "checkpoint"),
        root.tool("new_context", {}, expect="Previous context window id:"),
        root.tool("list_items", {"limit": 20}, "recall"),
    ]
    case.script(
        root,
        [
            root.turn(12, root.post("audit"), first, root.join()),
            root.turn(
                14,
                root.board(),
                root.followup("worker", 1),
                root.parallel(3),
                root.join(),
            ),
            root.turn(8, root.followup("worker", 2), root.join(), root.patch()),
            root.turn(6, second, root.join()),
            root.turn(6, reset),
        ],
    )
    case.script(
        worker,
        [
            worker.turn(31, worker.post(), worker.patch()),
            worker.turn(16, worker.board()),
            worker.turn(15, worker.post()),
        ],
    )
    case.script(reviewer, [reviewer.turn(18, reviewer.parallel(3))])
    case.script(left, [left.turn(14, left.post(), left.failure())])
    case.script(right, [right.turn(21, right.yielded())])
    assist = one.spawn(("helper", "none", astra, "worker"))
    explore = two.spawn(("scout", "none", sol, "worker"))
    case.script(
        one,
        [
            one.turn(9, one.lookup(3)),
            one.turn(13, assist, one.join()),
            one.turn(6, one.poll()),
            one.turn(10, one.lookup(17)),
            one.turn(4),
        ],
    )
    case.script(two, [two.turn(4, explore, two.join()), two.turn(3)])
    case.script(three, [three.turn(3), three.turn(3), three.turn(6, three.patch())])
    case.script(helper, [helper.turn(15)])
    case.script(scout, [scout.turn(12, scout.post("scouting"))])
    await case.serve()
    rpc = await case.app_server()
    root_id = await case.new_thread()
    for turn in range(5):
        await rpc.turn(root_id, case.prompt("root", turn))
    await rpc.call("thread/turns/list", {"threadId": root_id, "limit": 3})
    await rpc.call("thread/resume", {"threadId": root_id})
    fork = await rpc.call("thread/fork", {"threadId": root_id})
    assert fork["thread"]["id"] != root_id
    await rpc.call("config/read", {"cwd": str(case.work)})
    await rpc.call("model/list", {})
    reader = await Rpc.connect(case.socket)
    threads = [await case.new_thread(model) for model in (astra, sol, astra)]

    async def converse(name, thread, turns):
        for turn in range(turns):
            await rpc.turn(thread, case.prompt(name, turn))

    async with asyncio.TaskGroup() as group:
        for name, thread, turns in zip(("one", "two", "three"), threads, (5, 2, 3)):
            group.create_task(converse(name, thread, turns))
        await reader.call("thread/list", {"limit": 25})
        await reader.call("thread/read", {"threadId": root_id, "includeTurns": True})
    await reader.close()
    await case.stop()


async def execute(package, prefix):
    case = Case(package, prefix)
    try:
        await asyncio.wait_for(team(case), 900)
        case.finish()
    finally:
        if hasattr(case, "provider") and case.provider.errors:
            print(case.provider.errors, file=sys.stderr)
        await case.close()


if __name__ == "__main__":
    if not __debug__:
        sys.exit("Run without -O so the fixture checks are enabled")
    package, *prefix = sys.argv[1:]
    asyncio.run(execute(Path(package), prefix))
