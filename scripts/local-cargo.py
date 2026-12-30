#!/usr/bin/env python3

# Local recipes use a small profile while explicit selections and CI stay unchanged.
# Each checkout has its own cache, so builds in different checkouts never wait on each other.
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
from contextlib import ExitStack
from datetime import date
from pathlib import Path

CHECKOUT = Path(__file__).resolve().parents[1]
STALE_AFTER = 2 * 86400
# Below this free space, evict caches idle for an hour, oldest first.
MIN_FREE_BYTES = 200 * 2**30


def common_root() -> Path:
    common = subprocess.check_output(
        [
            "git",
            "-C",
            str(CHECKOUT),
            "rev-parse",
            "--path-format=absolute",
            "--git-common-dir",
        ],
        text=True,
    ).strip()
    return Path(common).parent


def checkout_cache() -> Path:
    slot = CHECKOUT.parent.name if CHECKOUT.name == "worktree" else CHECKOUT.name
    digest = hashlib.sha256(str(CHECKOUT).encode()).hexdigest()[:8]
    return common_root() / "codex-rs/target/checkouts" / f"{slot}-{digest}"


def target_dir() -> str:
    return os.environ.get("CARGO_TARGET_DIR") or str(checkout_cache())


def lock_cargo(held: ExitStack, cache: Path) -> None:
    """Hold Cargo's own locks, or raise BlockingIOError if a direct command uses them."""
    import fcntl

    for path in (*cache.glob("*/.cargo*lock"), *cache.glob("*/*/.cargo*lock")):
        fcntl.flock(held.enter_context(path.open("a")), fcntl.LOCK_EX | fcntl.LOCK_NB)


def runs_executable(cache: Path) -> bool:
    # Other users' processes are unreadable, and they do not run local builds.
    for process in Path("/proc").iterdir():
        try:
            if (process / "exe").readlink().is_relative_to(cache):
                return True
        except OSError:
            continue
    return False


def prune_caches(cache: Path, own_lock: Path) -> list[str]:
    """Remove this cache's stale incremental state and other checkouts' idle caches."""
    import fcntl

    if sys.platform != "linux":
        return []
    removed = []
    with ExitStack() as held:
        try:
            lock_cargo(held, cache)
            for state in cache.glob("*/incremental/*"):
                if time.time() - state.stat().st_mtime > STALE_AFTER:
                    shutil.rmtree(state)
                    removed.append(f"{state.parent.parent.name}/{state.name}")
        except BlockingIOError:
            pass  # A direct Cargo command is using this cache.
    for lock_path in sorted(
        cache.parent.glob("*.lock"), key=lambda path: path.stat().st_mtime
    ):
        low_space = shutil.disk_usage(cache.parent).free < MIN_FREE_BYTES
        idle_limit = 3600 if low_space else STALE_AFTER
        if time.time() - lock_path.stat().st_mtime < idle_limit:
            break
        other = lock_path.with_name(lock_path.name.removesuffix(".lock"))
        if lock_path == own_lock:
            continue
        with ExitStack() as held:
            try:
                fcntl.flock(
                    held.enter_context(lock_path.open("a")),
                    fcntl.LOCK_EX | fcntl.LOCK_NB,
                )
                lock_cargo(held, other)
            except BlockingIOError:
                continue
            if time.time() - lock_path.stat().st_mtime < idle_limit:
                continue  # Used while this process was checking it.
            if lock_path.stat().st_size:
                continue  # First created for an explicit target; not ours to evict.
            if other.is_dir() and not runs_executable(other):
                shutil.rmtree(other)
                removed.append(other.name)
    return removed


def read_status(path: Path, *, active: bool) -> dict:
    """Only the live publisher holds the status lock; cache cleanup never does."""
    import fcntl

    try:
        with path.open() as stream:
            if active:
                try:
                    fcntl.flock(stream, fcntl.LOCK_SH | fcntl.LOCK_NB)
                except BlockingIOError:
                    pass
                else:
                    return {}  # Completed or interrupted before the lock was released.
            record = json.load(stream)
            return record if isinstance(record, dict) else {}
    except FileNotFoundError:
        return {}
    except (OSError, ValueError) as error:
        print(f"Cannot read Cargo status: {error}", file=sys.stderr)
        return {}


def write_status(path: Path, record: dict, held: ExitStack) -> None:
    """Publish atomically. Diagnostics must never prevent or invalidate a build."""
    import fcntl

    try:
        stream = held.enter_context(
            tempfile.NamedTemporaryFile(dir=path.parent, delete=False, buffering=0)
        )
        try:
            stream.write(json.dumps(record).encode())
            if "exit_code" not in record:
                fcntl.flock(stream, fcntl.LOCK_EX | fcntl.LOCK_NB)
            os.replace(stream.name, path)
        except OSError:
            Path(stream.name).unlink(missing_ok=True)
            raise
    except OSError as error:
        print(f"Cannot publish Cargo status: {error}", file=sys.stderr)


def batch_targets(binary_ids: list[str]) -> list[str]:
    """Build the requested nextest binaries together, keeping name filters separate."""
    if not binary_ids:
        raise SystemExit("--batch requires at least one nextest binary ID")
    args = []
    filters = []
    for binary_id in dict.fromkeys(binary_ids):
        if not re.fullmatch(r"[\w-]+(?:::(?:bin/)?[\w-]+)?", binary_id):
            raise SystemExit(f"invalid nextest binary ID: {binary_id}")
        package, _, target = binary_id.partition("::")
        args.append(f"--package={package}")
        if not target:
            args.append("--lib")
        elif target.startswith("bin/"):
            args.append(f"--bin={target[4:]}")
        else:
            args.append(f"--test={target}")
        # Cargo applies target names across all selected packages.
        filters.append(f"binary_id(={binary_id})")
    return [*dict.fromkeys(args), "-E", " | ".join(filters)]


def share_graph(args: list[str], option: str) -> None:
    """Give local builds and tests the same dependency features, so they share artifacts."""
    end = args.index("--") if "--" in args else len(args)
    pairs = list(zip(args[:end], args[1:end]))
    if (option, "dev-small") not in pairs and f"{option}=dev-small" not in args[:end]:
        return
    # Cargo 1.99 gates unification on its channel. This variable affects only Cargo;
    # RUSTC_BOOTSTRAP would also reach rustc and dependency build scripts.
    os.environ["__CARGO_TEST_CHANNEL_OVERRIDE_DO_NOT_USE_THIS"] = "nightly"
    os.environ["CARGO_UNSTABLE_FEATURE_UNIFICATION"] = "true"
    os.environ["CARGO_RESOLVER_FEATURE_UNIFICATION"] = "workspace"
    # Any test target makes Cargo include dev-dependency features. Add a tiny one
    # to CLI builds, or they and the tests compile most workspace crates twice.
    if "build" in args[:3] and ("-p", "codex-cli") in pairs and "--bin" in args:
        args[end:end] = ["-p", "codex-utils-rustls-provider", "--test", "provider"]


def main() -> int:
    started = time.monotonic()
    args = sys.argv[1:]
    if args == ["--print-target-dir"]:
        print(
            os.environ.get("CARGO_TARGET_DIR")
            or ("target" if os.environ.get("CI") or os.name == "nt" else target_dir())
        )
        return 0
    show_status = args[:1] == ["--status"]
    if show_status and not (
        len(args) == 1
        or (len(args) == 3 and args[1] == "--target-dir")
        or (len(args) == 2 and args[1].startswith("--target-dir="))
    ):
        print("Usage: local-cargo.py --status [--target-dir PATH]", file=sys.stderr)
        return 2
    cargo_args = args[: args.index("--")] if "--" in args else args
    offset = int(bool(args and args[0].startswith("+")))
    nextest = args[offset : offset + 2] == ["nextest", "run"]
    if nextest and "--batch" in cargo_args:
        start = cargo_args.index("--batch")
        if any(arg.startswith(("-E", "--filterset")) for arg in cargo_args[:start]):
            raise SystemExit("use test names after -- instead of -E with --batch")
        targets = batch_targets(cargo_args[start + 1 :])
        args[start : len(cargo_args)] = targets
        cargo_args = args[: start + len(targets)]
    option = "--cargo-profile" if nextest else "--profile"
    if (
        not show_status
        and not os.environ.get("CI")
        and not any(
            arg in (option, "--release", "-r") or arg.startswith(f"{option}=")
            for arg in cargo_args
        )
    ):
        position = offset + (2 if nextest else 1)
        args[position:position] = [option, "dev-small"]
    if not (show_status or os.environ.get("CI") or os.name == "nt"):
        share_graph(args, option)
    if os.environ.get("CI") or os.name == "nt":
        if show_status:
            print(json.dumps({"status": "unavailable"}))
            return 0
        return subprocess.call(["cargo", *args])
    import fcntl

    command = args[offset] if len(args) > offset else ""
    default_cache = checkout_cache()
    default_target = os.environ.get("CARGO_TARGET_DIR") or str(default_cache)
    effective_target = default_target
    managed = not os.environ.get("CARGO_TARGET_DIR")
    for index, arg in enumerate(cargo_args):
        if arg == "--target-dir" and index + 1 < len(cargo_args):
            effective_target, managed = cargo_args[index + 1], False
        elif arg.startswith("--target-dir="):
            effective_target, managed = arg.split("=", 1)[1], False
    cache = Path(effective_target).resolve()
    # Every checkout must agree on the lock, even with an explicit target.
    in_cache_root = cache.parent == default_cache.parent.resolve()
    lock_path = (
        Path(f"{cache}.lock") if in_cache_root else cache / ".asm-local-cargo.lock"
    )
    status_path = lock_path.with_suffix(".lock.status.json")
    if show_status:
        current = {"status": "idle", "target_dir": str(cache)}
        try:
            with lock_path.open() as lock:
                try:
                    fcntl.flock(lock, fcntl.LOCK_SH | fcntl.LOCK_NB)
                except BlockingIOError:
                    active = read_status(status_path, active=True) or None
                    current.update(status="active" if active else "busy", active=active)
                else:
                    last = read_status(status_path, active=False)
                    if "exit_code" in last:
                        current["last"] = last
        except FileNotFoundError:
            pass
        print(json.dumps(current))
        return 0

    root = common_root()
    ownership = ExitStack()
    owner = os.environ.get("SEN_VALIDATION_OWNER") or os.environ.get("CODEX_THREAD_ID")
    checkout_wait = 0.0
    validation = command in {"build", "check", "clippy", "nextest"}
    source = Path.cwd()
    for index, arg in enumerate(cargo_args):
        if arg == "--manifest-path" and index + 1 < len(cargo_args):
            source = Path(cargo_args[index + 1]).resolve().parent
        elif arg.startswith("--manifest-path="):
            source = Path(arg.split("=", 1)[1]).resolve().parent
    for checkout in (source, *source.parents):
        if (
            checkout.name == "worktree"
            and checkout.parent.parent == root / ".agents/dev-worktrees"
        ):
            checkout_lock = ownership.enter_context(
                (checkout.parent / "checkout.lock").open("a")
            )
            waiting = time.monotonic()
            fcntl.flock(checkout_lock, fcntl.LOCK_SH)
            checkout_wait = time.monotonic() - waiting
            lease_path = checkout.parent / "lease.json"
            if validation and owner and lease_path.exists():
                lease = json.loads(lease_path.read_text())
                if owner != lease["owner"]:
                    print(
                        f"Local Cargo checkout {checkout} is leased to {lease['owner']} "
                        f"on {lease['branch']}; coordinate with that owner or use another slot.",
                        file=sys.stderr,
                    )
                    ownership.close()
                    return 2
            break
    env = {**os.environ, "CARGO_TARGET_DIR": default_target}
    source_checkout = subprocess.run(
        ["git", "-C", str(source), "rev-parse", "--show-toplevel"],
        text=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL,
    )
    if (
        source_checkout.returncode == 0
        and "RUSTC_WORKSPACE_WRAPPER" not in env
        and "CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER" not in env
    ):
        env["RUSTC_WORKSPACE_WRAPPER"] = str(
            Path(source_checkout.stdout.strip()) / "scripts/local-rustc-workspace.sh"
        )
    if managed:
        lock_path.parent.mkdir(parents=True, exist_ok=True)
        lock_path.touch()
    if not validation:
        with ownership:
            return subprocess.call(["cargo", *args], env=env)

    cache.mkdir(parents=True, exist_ok=True)
    if in_cache_root and not managed:
        try:
            with lock_path.open("x") as marker:
                marker.write("explicit")
        except FileExistsError:
            pass  # Keep the existing target's ownership.
    logs = root / ".agents/dev-build-cache" / date.today().isoformat()
    logs.mkdir(parents=True, exist_ok=True)
    log_path = logs / f"cargo-{time.time_ns()}-{os.getpid()}.log"
    env.setdefault("CARGO_LOG", "cargo::core::compiler::fingerprint=info")
    toolchain = args[:offset]
    source_head = subprocess.run(
        ["git", "-C", str(source), "rev-parse", "HEAD"],
        text=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL,
    )
    inputs = {
        "source": {
            "path": str(source),
            "head": source_head.stdout.strip() if source_head.returncode == 0 else None,
            "dirty": bool(
                subprocess.check_output(
                    ["git", "-C", str(source), "status", "--porcelain"]
                )
            )
            if source_head.returncode == 0
            else None,
        },
        "cwd": str(Path.cwd()),
        "argv": ["cargo", *args],
        "owner": owner,
        "target_dir": str(cache),
        "rustc": subprocess.check_output(
            ["rustc", *toolchain, "-vV"], text=True, env=env
        ),
        "env": {
            key: env.get(key)
            for key in (
                "RUSTUP_TOOLCHAIN",
                "RUSTFLAGS",
                "CARGO_ENCODED_RUSTFLAGS",
                "RUSTC_WRAPPER",
                "RUSTC_WORKSPACE_WRAPPER",
                "CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER",
                "RUSTY_V8_ARCHIVE",
                "RUSTY_V8_SRC_BINDING_PATH",
                "AWS_LC_SYS_NO_JITTER_ENTROPY",
                "CARGO_LOG",
            )
        },
    }
    # Narrow nextest runs do not build binaries owned by sibling packages.
    commands = []
    flags = {arg.partition("=")[0] for arg in cargo_args}
    library_only = "--lib" in flags and not flags.intersection(
        {"--test", "--tests", "--all-targets"}
    )
    skip_fixtures = {
        "--archive-file",
        "--binaries-metadata",
        "--unit-graph",
        "-h",
        "--help",
    }
    if nextest and not library_only and flags.isdisjoint(skip_fixtures):
        packages = set()
        build = ["cargo", *toolchain, "build", "--target-dir", str(cache)]
        options = iter(args[offset + 2 :])
        for arg in options:
            if arg == "--":
                break
            key, _, value = arg.partition("=")
            if key in ("-p", "--package"):
                packages.add(value or next(options, ""))
            elif arg.startswith("-p"):
                packages.add(arg[2:])
            elif key in (
                "--cargo-profile",
                "--build-jobs",
                "--target",
                "--manifest-path",
                "--config",
            ):
                flag = {"--cargo-profile": "--profile", "--build-jobs": "--jobs"}.get(
                    key, key
                )
                build.extend([flag, value or next(options, "")])
            elif key in ("--release", "-r", "--locked", "--offline", "--frozen"):
                build.append(key)
        if packages & {"codex-core", "codex-app-server", "codex-tui"}:
            # Match the CLI/host pair and the test servers declared by these
            # crates' BUILD.bazel files. Let Cargo validate freshness under the lock.
            for package, binary in (
                ("codex-cli", "codex"),
                ("codex-code-mode-host", "codex-code-mode-host"),
                ("codex-rmcp-client", "test_stdio_server"),
            ):
                build.extend(["-p", package, "--bin", binary])
            if "codex-core" in packages:
                build.extend(["--bin", "test_streamable_http_server"])
            if packages & {"codex-core", "codex-app-server"}:
                build.extend(
                    [
                        "-p",
                        "codex-message-board-mcp",
                        "--bin",
                        "codex-message-board-mcp",
                    ]
                )
            share_graph(build, "--profile")
            commands.append(build)
    commands.append(["cargo", *args])
    print(f"Cargo diagnostics: {log_path}", file=sys.stderr)
    with (
        ownership,
        lock_path.open("a") as lock,
        log_path.open("wb") as log,
        ExitStack() as publisher,
    ):
        log.write((json.dumps(inputs, indent=2) + "\n").encode())
        log.flush()
        waiting = time.monotonic()
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            print(f"Waiting for local Cargo cache: {cache}", file=sys.stderr)
            active = read_status(status_path, active=True)
            if (
                command in {"build", "check"}
                and active.get("command") in ("build", "check")
                and active.get("checkout") == source_checkout.stdout.strip()
            ):
                print(
                    f"Cargo {command} may overlap the active Cargo {active['command']}; "
                    f"compare coverage. Active log: {active.get('log')}",
                    file=sys.stderr,
                )
            fcntl.flock(lock, fcntl.LOCK_EX)
        queue = checkout_wait + (time.monotonic() - waiting)
        active = {
            "command": command,
            "owner": owner,
            "started_at": time.time(),
            "checkout": source_checkout.stdout.strip(),
            "argv": inputs["argv"],
            "log": str(log_path),
        }
        last_check = (
            read_status(status_path, active=False) if command == "build" else {}
        )
        check_before_build = (
            last_check.get("command") == "check"
            and last_check.get("exit_code") == 0
            and last_check.get("checkout") == active["checkout"]
            and isinstance(last_check.get("completed_at"), (int, float))
            and 0 <= active["started_at"] - last_check["completed_at"] <= 300
        )
        if check_before_build:
            print(
                f"A recent Cargo check may overlap this build; compare coverage. "
                f"Check log: {last_check.get('log')}",
                file=sys.stderr,
            )
        write_status(status_path, active, publisher)
        cleanup_started = time.monotonic()
        if managed:
            try:
                pruned = prune_caches(cache, lock_path)
            except OSError as error:  # Cleanup must never fail a build.
                pruned = f"stopped: {error}"
            log.write(f"pruned={pruned}\n".encode())
            log.flush()
        cargo_started = time.monotonic()
        for command_args in commands:
            with subprocess.Popen(
                command_args, env=env, stderr=subprocess.PIPE
            ) as child:
                for chunk in iter(lambda: child.stderr.read1(65536), b""):
                    log.write(chunk)
                    sys.stderr.buffer.write(chunk)
                    sys.stderr.buffer.flush()
                result = child.wait()
            if command_args is commands[0] and len(commands) > 1:
                fixture_seconds = time.monotonic() - cargo_started
            if result:
                break
        cargo_seconds = time.monotonic() - cargo_started
        if in_cache_root:
            lock_path.touch()  # Idle time starts when the build ends.
        timing = {
            "queue_seconds": round(queue, 6),
            "cleanup_seconds": round(cargo_started - cleanup_started, 6),
            "cargo_seconds": round(cargo_seconds, 6),
            "total_seconds": round(time.monotonic() - started, 6),
            "check_before_build": check_before_build,
        }
        if len(commands) > 1:
            timing["fixture_seconds"] = round(fixture_seconds, 6)
        log.write(f"\ntiming={json.dumps(timing)}\n".encode())
        log.write(f"\nexit_code={result}\n".encode())
        write_status(
            status_path,
            {
                **active,
                "exit_code": result,
                "completed_at": time.time(),
                "timing": timing,
            },
            publisher,
        )
        return result


if __name__ == "__main__":
    raise SystemExit(main())
