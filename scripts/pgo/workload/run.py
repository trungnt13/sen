"""Trace the v3 CLI through offline workloads shaped like real use."""

import argparse
import asyncio
import json
import os
import random
import shutil
import signal
import ssl
import subprocess
import sys
import tempfile
import time
from pathlib import Path

import zstandard
from aiohttp import ClientSession, UnixConnector, WSMsgType, web
from server import Provider, Thread

from scripts import HEAVY, Author, Project

HERE = Path(__file__).resolve().parent
CODEX_RS = HERE.parents[2] / "codex-rs"
SEED = 64103
COMPRESSION = {"x-codex-app-server-compression": "zstd-stream-v1"}
MODELS = {"gpt-6.3-astra": 420000, "gpt-6.2-sol": 484000, "gpt-6.1-terra": 420000}


class Rpc:
    """App-server client over a Unix WebSocket (plain or zstd) or stdio."""

    def __init__(self):
        self.next = 0
        self.replies, self.turns, self.events = {}, {}, {}
        self.fresh = []  # Threads that moved to a fresh context window.
        self.failure = None

    @classmethod
    async def connect(cls, socket, compressed):
        self = cls()
        self.http = ClientSession(connector=UnixConnector(path=str(socket)))
        self.ws = await self.http.ws_connect(
            "http://localhost/",
            headers=COMPRESSION if compressed else {},
            max_msg_size=0,
        )
        echoed = "x-codex-app-server-compression" in self.ws._response.headers
        assert echoed == compressed, "Unexpected app-server compression"
        self.encoder = (
            zstandard.ZstdCompressor(level=-7).compressobj() if compressed else None
        )
        self.decoder = (
            zstandard.ZstdDecompressor().decompressobj() if compressed else None
        )
        self.reader = asyncio.create_task(self.read_socket())
        await self.initialize()
        return self

    @classmethod
    async def stdio(cls, process):
        self = cls()
        self.ws, self.process = None, process
        self.reader = asyncio.create_task(self.read_pipe())
        await self.initialize()
        return self

    async def initialize(self):
        info = {"name": "Codex Desktop", "title": "Codex Desktop", "version": "1.0.0"}
        await self.call(
            "initialize",
            {"clientInfo": info, "capabilities": {"experimentalApi": True}},
        )
        await self.send({"method": "initialized"})

    async def read_socket(self):
        async for frame in self.ws:
            if frame.type == WSMsgType.BINARY:
                self.receive(json.loads(self.decoder.decompress(frame.data)))
            elif frame.type == WSMsgType.TEXT:
                self.receive(json.loads(frame.data))

    async def read_pipe(self):
        while line := await self.process.stdout.readline():
            self.receive(json.loads(line))

    def receive(self, event):
        if "method" not in event:
            self.replies.pop(event["id"]).set_result(event)
            return
        method, params = event["method"], event.get("params") or {}
        self.events[method] = self.events.get(method, 0) + 1
        text = str((params.get("item") or {}).get("text"))
        if method == "item/completed" and "New context started" in text:
            self.fresh.append(params["threadId"])
        if method == "turn/completed":
            self.turns.setdefault(
                (params["threadId"], params["turn"]["id"]), asyncio.Future()
            ).set_result(params["turn"])
        elif "id" in event:
            self.failure = f"Unexpected server request {method}"

    async def send(self, value):
        data = json.dumps(value)
        if self.ws is None:
            self.process.stdin.write(data.encode() + b"\n")
            await self.process.stdin.drain()
        elif self.encoder:
            packed = self.encoder.compress(data.encode())
            await self.ws.send_bytes(
                packed + self.encoder.flush(zstandard.COMPRESSOBJ_FLUSH_BLOCK)
            )
        else:
            await self.ws.send_str(data)

    async def call(self, method, params):
        self.next += 1
        number = self.next
        reply = self.replies[number] = asyncio.get_running_loop().create_future()
        await self.send({"id": number, "method": method, "params": params})
        result = await asyncio.wait_for(reply, 60)
        if "error" in result:
            raise RuntimeError(f"{method}: {result['error']}")
        return result["result"]

    async def start(self, thread, prompt):
        turn = (
            await self.call(
                "turn/start",
                {"threadId": thread, "input": [{"type": "text", "text": prompt}]},
            )
        )["turn"]["id"]
        return turn, self.turns.setdefault((thread, turn), asyncio.Future())

    async def turn(self, thread, prompt, status="completed"):
        turn, done = await self.start(thread, prompt)
        result = await asyncio.wait_for(done, 300)
        assert result["status"] == status, result
        return turn

    async def close(self):
        if self.ws is not None:
            await self.ws.close()
            await self.http.close()
        await self.reader


class Hold:
    """Keeps one scripted response open until the driver steers or interrupts the turn."""

    def __init__(self):
        self.reached = asyncio.Event()


class Case:
    """One CLI process with its own home, project and provider."""

    def __init__(self, args, name, root):
        self.args, self.name, self.root = args, name, root
        self.home, self.work, self.temporary = (
            root / name for name in ("home", "work", "tmp")
        )
        for path in (self.home, self.work, self.temporary):
            path.mkdir()
        self.project = Project(self.work, f"{args.seed}:{name}")
        self.rng = random.Random(f"{args.seed}:{name}:driver")
        self.threads = []
        self.report = {}
        self.skip = 0  # Requests made while preparing saved conversations.
        git_env = {
            "PATH": os.environ["PATH"],
            "GIT_CONFIG_GLOBAL": os.devnull,
            "GIT_CONFIG_NOSYSTEM": "1",
        }
        git = [
            "git",
            "-C",
            str(self.work),
            "-c",
            "user.name=fixture",
            "-c",
            "user.email=fixture@localhost",
        ]
        subprocess.run([*git, "init", "-q"], env=git_env, check=True)
        for pattern in ("logs", "data", "src", "."):
            subprocess.run([*git, "add", pattern], env=git_env, check=True)
            subprocess.run(
                [*git, "commit", "-q", "--allow-empty", "-m", f"Add {pattern}"],
                env=git_env,
                check=True,
            )

    def author(self, name, **options):
        return Author(self.project, self.args.seed, name, **options)

    def script(self, name, turns, chunks):
        self.threads.append(
            Thread(
                name, turns, chunks, random.Random(f"{self.args.seed}:{name}:stream")
            )
        )

    def prompt(self, name, turn, words=None):
        words = words or self.rng.choice((10, 10, 14, 25, 150))
        return f"[[pgo:{name}:{turn}]] {self.project.prose(words)}"

    async def serve(self, *, tls=False, sockets_config=True, **options):
        self.provider = Provider(self.threads, **options)
        self.runner = web.AppRunner(self.provider.app(), access_log=None)
        await self.runner.setup()
        plain = web.TCPSite(self.runner, "127.0.0.1", 0)
        await plain.start()
        port = plain._server.sockets[0].getsockname()[1]
        base = f"http://127.0.0.1:{port}"
        self.env = {
            "HOME": str(self.home),
            "CODEX_HOME": str(self.home),
            "TMPDIR": str(self.temporary),
            "PATH": f"{self.args.package / 'codex-path'}:{os.environ['PATH']}",
            "LANG": "C.UTF-8",
            "PGO_DUMMY": "fixture",
        }
        provider_url = base
        if tls:
            cert, key = self.root / "cert.pem", self.root / "key.pem"
            authority, authority_key = self.root / "ca.pem", self.root / "ca-key.pem"
            create = [
                "openssl",
                "req",
                "-x509",
                "-newkey",
                "rsa:2048",
                "-nodes",
                "-days",
                "2",
            ]
            for command in (
                [
                    *create,
                    "-subj",
                    "/CN=PGO fixture CA",
                    "-keyout",
                    authority_key,
                    "-out",
                    authority,
                ],
                [
                    *create,
                    "-subj",
                    "/CN=127.0.0.1",
                    "-CA",
                    authority,
                    "-CAkey",
                    authority_key,
                    "-addext",
                    "subjectAltName=IP:127.0.0.1",
                    "-addext",
                    "basicConstraints=critical,CA:FALSE",
                    "-keyout",
                    key,
                    "-out",
                    cert,
                ],
            ):
                subprocess.run(command, check=True, capture_output=True)
            context = ssl.create_default_context(ssl.Purpose.CLIENT_AUTH)
            context.load_cert_chain(cert, key)
            secure = web.TCPSite(self.runner, "127.0.0.1", 0, ssl_context=context)
            await secure.start()
            provider_url = (
                f"https://127.0.0.1:{secure._server.sockets[0].getsockname()[1]}"
            )
            self.env["CODEX_CA_CERTIFICATE"] = str(authority)
        config = (HERE / "config.toml").read_text()
        for key, value in (
            ("@PROVIDER@", provider_url),
            ("@LOCAL@", base),
            ("@WEBSOCKETS@", str(sockets_config).lower()),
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

    async def spawn(self, *arguments, **options):
        self.stderr = (self.root / "stderr.txt").open("ab")
        self.process = await asyncio.create_subprocess_exec(
            self.args.qemu,
            "-cpu",
            "max",
            "-0",
            "sen",
            "-d",
            "in_asm",
            "-D",
            self.args.scratch / "traces" / f"{self.name}.%d",
            self.args.package / "bin/codex",
            "--no-daemon",
            *arguments,
            cwd=self.work,
            env=self.env,
            stderr=self.stderr,
            limit=1 << 28,
            **options,
        )
        return self.process

    async def app_server(self, *, stdio=False, compressed=False):
        if stdio:
            pipe = asyncio.subprocess.PIPE
            await self.spawn(
                "app-server",
                "--listen",
                "stdio://",
                stdin=pipe,
                stdout=pipe,
            )
            self.rpc = await Rpc.stdio(self.process)
            return self.rpc
        self.socket = self.root / "app.sock"
        await self.spawn(
            "app-server",
            "--listen",
            f"unix://{self.socket}",
            stdin=asyncio.subprocess.DEVNULL,
        )
        for _ in range(1200):
            if self.socket.exists():
                break
            assert self.process.returncode is None, "The app-server stopped early"
            await asyncio.sleep(0.05)
        self.rpc = await Rpc.connect(self.socket, compressed)
        return self.rpc

    async def new_thread(self, model="gpt-6.3-astra"):
        return (
            await self.rpc.call("thread/start", {"cwd": str(self.work), "model": model})
        )["thread"]["id"]

    async def stop(self):
        """End the CLI normally before starting or collecting another trace."""
        await asyncio.sleep(0.5)
        self.usage = (
            Path(f"/proc/{self.process.pid}/stat")
            .read_text()
            .rsplit(")", 1)[1]
            .split()[11:13]
        )
        self.peak = next(
            int(line.split()[1])
            for line in Path(f"/proc/{self.process.pid}/status")
            .read_text()
            .splitlines()
            if line.startswith("VmHWM")
        )
        if self.rpc.ws is None:
            self.process.stdin.close()
        else:
            await self.rpc.close()
            self.process.send_signal(signal.SIGTERM)
        code = await asyncio.wait_for(self.process.wait(), 60)
        assert code == 0, f"The app-server exited with {code}"

    def finish(self):
        provider = self.provider
        assert not provider.errors, provider.errors[:3]
        assert not provider.unexpected, sorted(set(provider.unexpected))
        assert self.name == "exec" or not self.rpc.failure, self.rpc.failure
        for thread in provider.threads.values():
            assert thread.done + thread.skipped == len(thread.turns), (
                f"{thread.key}: finished {thread.done} of {len(thread.turns)} turns"
            )
        requests = [r for r in provider.requests[self.skip :] if not r["warmup"]]
        self.report.update(
            counts=provider.counts,
            peak_context={t.key: t.peak for t in provider.threads.values()},
            contexts=[r["context"] for r in requests if "context" in r],
            cached=sum(r.get("cached", 0) for r in requests),
            request_mb=round(sum(r["bytes"] for r in requests) / 1e6, 2),
            models=sorted(
                {(r["model"], r["effort"], r["tier"]) for r in requests}, key=str
            ),
        )
        if self.name != "exec":
            ticks = os.sysconf("SC_CLK_TCK")
            self.report.update(
                cpu_seconds=round(sum(map(int, self.usage)) / ticks, 2),
                peak_rss_mb=self.peak // 1024,
                notifications=sum(self.rpc.events.values()),
            )

    async def close(self):
        if getattr(self, "process", None) and self.process.returncode is None:
            self.process.kill()
            await self.process.wait()
        if hasattr(self, "runner"):
            await self.runner.cleanup()


async def long(case):
    """One long Desktop conversation: many steps, steering, a cost checkpoint and a fresh window."""
    author = case.author("long", weights=HEAVY)
    counts = (16, 5, 60, 3, 7, 12, 4, 8, 5, 2, 6, 4, 5, 2, 4, 3)
    extra = {
        0: (author.patch(), author.patch()),
        2: (
            author.parallel(6),
            author.yielded(),
            author.poll(),
            author.large(),
            author.poll(),
        ),
        11: (author.memory(), author.new_context(), author.recall()),
        7: (author.terminal(),),
    }
    case.script(
        "long",
        [author.turn(n, *extra.get(i, ())) for i, n in enumerate(counts)],
        (7, 19, 9, 35),
    )
    await case.serve()
    rpc = await case.app_server(compressed=True)
    hold = case.provider.holds[("long", 2, 12)] = Hold()
    thread = await case.new_thread()
    for turn in range(len(counts)):
        if turn == 2:
            number, done = await rpc.start(thread, case.prompt("long", turn))
            await asyncio.wait_for(hold.reached.wait(), 120)
            await rpc.call(
                "turn/steer",
                {
                    "threadId": thread,
                    "expectedTurnId": number,
                    "input": [{"type": "text", "text": case.project.prose(12)}],
                },
            )
            assert (await asyncio.wait_for(done, 300))["status"] == "completed"
        else:
            await rpc.turn(thread, case.prompt("long", turn))
    await case.stop()


async def team(case):
    """A root directing two waves of two subagents, over TLS."""
    chunks = (11, 6, 25, 16)
    root, worker, reviewer, left, right = (
        case.author(name, weights=HEAVY)
        for name in ("root", "worker", "reviewer", "left", "right")
    )
    astra, sol = "gpt-6.3-astra", "gpt-6.2-sol"
    case.script(
        "root",
        [
            root.turn(
                12,
                root.post("audit"),
                root.spawn(
                    ("worker", "all", astra, "worker"),
                    ("reviewer", "none", sol, "reviewer"),
                ),
                root.join(),
            ),
            root.turn(
                14,
                root.board(),
                root.followup("worker", 1),
                root.parallel(3),
                root.join(),
            ),
            root.turn(8, root.followup("worker", 2), root.join(), root.patch()),
            root.turn(
                6,
                root.spawn(
                    ("left", "none", astra, "worker"),
                    ("right", "none", astra, "worker"),
                ),
                root.join(),
            ),
            root.turn(5, root.board()),
        ],
        chunks,
    )
    case.script(
        "worker",
        [
            worker.turn(31, worker.post(), worker.parallel(2), worker.patch()),
            worker.turn(16, worker.board()),
            worker.turn(15, worker.post()),
        ],
        chunks,
    )
    case.script("reviewer", [reviewer.turn(18, reviewer.parallel(3))], chunks)
    case.script("left", [left.turn(14, left.post(), left.failure())], chunks)
    case.script("right", [right.turn(21, right.yielded(), right.loop())], chunks)
    await case.serve(tls=True)
    rpc = await case.app_server()
    thread = await case.new_thread()
    for turn in range(5):
        await rpc.turn(thread, case.prompt("root", turn))
    await case.stop()


async def multi(case):
    """Three Desktop conversations at once on one server, with subagents, MCP and a second client."""
    chunks = (23, 4, 13)
    one, two, three, helper, scout = map(
        case.author, ("one", "two", "three", "helper", "scout")
    )
    astra, sol = "gpt-6.3-astra", "gpt-6.2-sol"
    case.script(
        "one",
        [
            one.turn(9, one.lookup(3)),
            one.turn(13, one.spawn(("helper", "none", astra, "worker")), one.join()),
            one.turn(6, one.poll()),
            one.turn(10, one.lookup(17)),
            one.turn(4),
        ],
        chunks,
    )
    case.script(
        "two",
        [
            two.turn(4, two.spawn(("scout", "none", sol, "worker")), two.join()),
            two.turn(3),
        ],
        chunks,
    )
    case.script(
        "three", [three.turn(3), three.turn(3), three.turn(6, three.patch())], chunks
    )
    case.script("helper", [helper.turn(15)], chunks)
    case.script("scout", [scout.turn(12, scout.post("scouting"))], chunks)
    await case.serve(deflate=False)
    rpc = await case.app_server(compressed=True)
    for method, params in (
        ("config/read", {"cwd": str(case.work)}),
        ("model/list", {}),
        ("thread/list", {"limit": 25}),
        ("thread/loaded/list", {}),
    ):
        await rpc.call(method, params)
    reader = await Rpc.connect(case.socket, False)
    threads = [await case.new_thread(model) for model in (astra, sol, astra)]
    hold = case.provider.holds[("three", 1, 1)] = Hold()
    case.provider.threads["three"].skipped = 1

    async def converse(name, thread, turns):
        for turn in range(turns):
            if (name, turn) == ("three", 1):
                number, done = await rpc.start(thread, case.prompt(name, turn))
                await asyncio.wait_for(hold.reached.wait(), 60)
                await rpc.call("turn/interrupt", {"threadId": thread, "turnId": number})
                assert (await asyncio.wait_for(done, 60))["status"] == "interrupted"
            else:
                await rpc.turn(thread, case.prompt(name, turn))

    async def watch():
        for _ in range(6):
            await reader.call("thread/list", {"limit": 25})
            await reader.call(
                "thread/read", {"threadId": threads[0], "includeTurns": True}
            )
            await asyncio.sleep(0.3)

    async with asyncio.TaskGroup() as group:
        for name, thread, turns in zip(("one", "two", "three"), threads, (5, 2, 3)):
            group.create_task(converse(name, thread, turns))
        group.create_task(watch())
    await reader.close()
    await case.stop()


async def store(case):
    """Reading, resuming, compacting and forking saved conversations of different sizes."""
    chunks = (18, 30, 8)
    names = ("small", "medium", "large", "huge")
    saved = (
        (5, 2),
        (14, 6, 9, 4),
        (30, 12, 8, 21, 6, 9),
        (60, 25, 40, 12, 33, 8, 16, 21),
    )
    for name, counts in zip(names, saved):
        author = case.author(name)
        later = {"huge": (14, 6, 4), "large": (3,)}.get(name, ())
        case.script(name, [author.turn(count) for count in (*counts, *later)], chunks)
    fork = case.author("fork")
    case.script("fork", [fork.turn(3)], chunks)
    await case.serve()
    config = case.home / "config.toml"
    config.write_text("thread_unload_delay_secs = 1\n" + config.read_text())
    rpc = await case.app_server()
    threads = {name: await case.new_thread() for name in names}
    async with asyncio.TaskGroup() as group:

        async def fill(name, count):
            for turn in range(count):
                await rpc.turn(threads[name], case.prompt(name, turn))

        for name, counts in zip(names, saved):
            group.create_task(fill(name, len(counts)))
    await case.stop()
    case.socket.unlink(missing_ok=True)
    case.skip = len(case.provider.requests)

    rpc = await case.app_server()
    huge = threads["huge"]
    await rpc.call("thread/list", {"limit": 25})
    for name in names:
        for _ in range(2):  # Cold, then warm.
            for direction in ("asc", "desc"):
                cursor = None
                for _ in range(3):
                    page = await rpc.call(
                        "thread/turns/list",
                        {
                            "threadId": threads[name],
                            "limit": 3,
                            "sortDirection": direction,
                            "cursor": cursor,
                        },
                    )
                    if not (cursor := page.get("nextCursor")):
                        break
        assert (
            await rpc.call(
                "thread/read", {"threadId": threads[name], "includeTurns": True}
            )
        )["thread"]["turns"]
    await rpc.call("thread/resume", {"threadId": huge})
    done = len(saved[3])
    await rpc.turn(huge, case.prompt("huge", done))
    fresh = rpc.fresh.count(huge)
    await rpc.call("thread/compact/start", {"threadId": huge})
    async with asyncio.timeout(60):
        while rpc.fresh.count(huge) == fresh:
            await asyncio.sleep(0.05)
    for turn in (done + 1, done + 2):
        await rpc.turn(huge, case.prompt("huge", turn))
    large = threads["large"]
    forked = (await rpc.call("thread/fork", {"threadId": large}))["thread"]["id"]
    assert forked != large
    await rpc.turn(forked, case.prompt("fork", 0))
    for thread in (huge, forked):
        await rpc.call("thread/unsubscribe", {"threadId": thread})
    async with asyncio.timeout(60):
        while (await rpc.call("thread/loaded/list", {}))["data"]:
            await asyncio.sleep(0.5)
    await rpc.call("thread/resume", {"threadId": large})
    await rpc.turn(large, case.prompt("large", len(saved[2])))
    await case.stop()


async def fallback(case):
    """WebSocket refused: full HTTP requests, server-sent events, one overload, over stdio."""
    author = case.author("fallback")
    case.script(
        "fallback",
        [
            author.turn(4, author.script()),
            author.turn(
                9, author.terminal(), author.poll(), author.failure(), author.patch()
            ),
            author.turn(3),
        ],
        (5, 21, 33, 2),
    )
    await case.serve(websocket=False, faults=("overload",))
    config = case.home / "config.toml"
    config.write_text(config.read_text().replace("max_retries = 0", "max_retries = 3"))
    rpc = await case.app_server(stdio=True)
    thread = await case.new_thread("gpt-6.2-sol")
    for turn in range(3):
        await rpc.turn(thread, case.prompt("fallback", turn))
    await case.stop()
    assert case.provider.counts.get("overloads") == 1 and case.provider.counts.get(
        "ws_refused"
    ), case.provider.counts


async def headless(case):
    """One codex exec run."""
    author = case.author("exec")
    case.script(
        "exec",
        [author.turn(7, author.parallel(2), author.script(), author.patch())],
        (29, 13, 7),
    )
    await case.serve(sockets_config=False)
    pipe = asyncio.subprocess.PIPE
    process = await case.spawn(
        "exec",
        "--json",
        "--skip-git-repo-check",
        case.prompt("exec", 0),
        stdin=asyncio.subprocess.DEVNULL,
        stdout=pipe,
    )
    output, _ = await asyncio.wait_for(process.communicate(), 120)
    events = [json.loads(line)["type"] for line in output.splitlines()]
    assert process.returncode == 0 and events[-1] == "turn.completed", (
        process.returncode,
        events[-3:],
    )


CASES = {
    "long": long,
    "team": team,
    "multi": multi,
    "store": store,
    "fallback": fallback,
    "exec": headless,
}


async def execute(args):
    failed = False
    for name in args.cases:
        with tempfile.TemporaryDirectory(prefix="pgo-", dir=args.scratch) as location:
            case = Case(args, name, Path(location))
            started = time.monotonic()
            try:
                await asyncio.wait_for(CASES[name](case), args.timeout)
                case.finish()
                print(
                    json.dumps(
                        {
                            "case": name,
                            "ok": True,
                            "seconds": round(time.monotonic() - started, 1),
                            **case.report,
                        }
                    ),
                    flush=True,
                )
            except Exception as error:
                failed = True
                provider = getattr(case, "provider", None)
                print(
                    json.dumps(
                        {
                            "case": name,
                            "ok": False,
                            "error": f"{type(error).__name__}: {error}"[:1500],
                            "provider": provider and provider.errors[:3],
                            "unexpected": provider and provider.unexpected[:5],
                            "counts": provider and provider.counts,
                        }
                    ),
                    flush=True,
                )
                print(
                    (case.root / "stderr.txt").read_text(errors="replace")[-2500:]
                    if (case.root / "stderr.txt").exists()
                    else "",
                    file=sys.stderr,
                )
            finally:
                await case.close()
    return failed


def isolate(args):
    """Re-run without a network, with the host read-only and without the real SEN home."""
    home = Path.home()
    with tempfile.TemporaryDirectory(prefix="pgo-", dir=home) as scratch:
        command = ["bwrap", "--die-with-parent", "--unshare-net", "--ro-bind", "/", "/"]
        command += ["--dev-bind", "/dev", "/dev", "--proc", "/proc", "--tmpfs", "/tmp"]
        command += ["--tmpfs", str(home / ".codex"), "--bind", scratch, scratch]
        command += ["--ro-bind", str(args.package), str(args.package)]
        command += ["--setenv", "PGO_SCRATCH", scratch, "--"]
        code = subprocess.run([*command, sys.executable, *sys.argv]).returncode
        if code == 0:
            shutil.move(Path(scratch, "traces"), args.traces)
    sys.exit(code)


def main():
    if not __debug__:
        sys.exit("Run without -O: the workload checks are assertions")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--package",
        type=lambda p: Path(p).resolve(),
        required=True,
        help="Package with bin/codex and its sidecars",
    )
    parser.add_argument(
        "--traces", required=True, type=Path, help="New directory for QEMU traces"
    )
    parser.add_argument(
        "--qemu", default="qemu-x86_64", help="QEMU user-mode binary or path"
    )
    parser.add_argument("--seed", type=int, default=SEED)
    parser.add_argument("--timeout", type=float, default=900)
    parser.add_argument("cases", nargs="*", default=list(CASES), metavar="CASE")
    args = parser.parse_args()
    if args.traces.exists():
        parser.error(f"Refusing to overwrite {args.traces}")
    if not set(args.cases).issubset(CASES):
        parser.error(f"Cases: {', '.join(CASES)}")
    if not (qemu := shutil.which(args.qemu)):
        parser.error(f"Cannot find QEMU: {args.qemu}")
    args.qemu = os.path.abspath(qemu)
    if not (scratch := os.environ.get("PGO_SCRATCH")):
        isolate(args)
    args.scratch = Path(scratch)
    (args.scratch / "traces").mkdir(mode=0o700)
    sys.exit(asyncio.run(execute(args)))


if __name__ == "__main__":
    main()
