#!/usr/bin/env python3

# Local recipes use a small profile while explicit selections and CI stay unchanged.
# Each checkout has its own cache, so builds in different checkouts never wait on each other.
import hashlib
import json
import os
import shutil
import subprocess
import sys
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
            if other.is_dir() and not runs_executable(other):
                shutil.rmtree(other)
                removed.append(other.name)
    return removed


def main() -> int:
    args = sys.argv[1:]
    if args == ["--print-target-dir"]:
        print(
            os.environ.get("CARGO_TARGET_DIR")
            or ("target" if os.environ.get("CI") or os.name == "nt" else target_dir())
        )
        return 0
    cargo_args = args[: args.index("--")] if "--" in args else args
    offset = int(bool(args and args[0].startswith("+")))
    nextest = args[offset : offset + 2] == ["nextest", "run"]
    option = "--cargo-profile" if nextest else "--profile"
    if not os.environ.get("CI") and not any(
        arg in (option, "--release", "-r") or arg.startswith(f"{option}=")
        for arg in cargo_args
    ):
        position = offset + (2 if nextest else 1)
        args[position:position] = [option, "dev-small"]
    if os.environ.get("CI") or os.name == "nt":
        return subprocess.call(["cargo", *args])
    import fcntl

    root = common_root()
    ownership = ExitStack()
    source = Path.cwd()
    for index, arg in enumerate(cargo_args):
        if arg == "--manifest-path" and index + 1 < len(cargo_args):
            source = Path(cargo_args[index + 1]).resolve().parent
        elif arg.startswith("--manifest-path="):
            source = Path(arg.split("=", 1)[1]).resolve().parent
    for checkout in (source, *source.parents):
        if checkout.parent.parent == root / ".agents/dev-worktrees":
            checkout_lock = ownership.enter_context(
                (checkout.parent / "checkout.lock").open("a")
            )
            fcntl.flock(checkout_lock, fcntl.LOCK_SH)
            break
    env = {**os.environ, "CARGO_TARGET_DIR": target_dir()}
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
    command = args[offset] if len(args) > offset else ""
    managed = not os.environ.get("CARGO_TARGET_DIR")
    lock_path = Path(f"{checkout_cache()}.lock")
    if managed:
        lock_path.parent.mkdir(parents=True, exist_ok=True)
        lock_path.touch()
    if command not in {"build", "check", "clippy", "nextest"}:
        with ownership:
            return subprocess.call(["cargo", *args], env=env)

    effective_target = env["CARGO_TARGET_DIR"]
    for index, arg in enumerate(cargo_args):
        if arg == "--target-dir" and index + 1 < len(cargo_args):
            effective_target, managed = cargo_args[index + 1], False
        elif arg.startswith("--target-dir="):
            effective_target, managed = arg.split("=", 1)[1], False
    cache = Path(effective_target).resolve()
    cache.mkdir(parents=True, exist_ok=True)
    if not managed:
        lock_path = cache / ".asm-local-cargo.lock"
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
        "argv": ["cargo", *(args[: args.index("--")] if "--" in args else args)],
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
    if nextest and not {"--lib", "--archive-file", "--help"}.intersection(cargo_args):
        packages = set()
        build = ["cargo", *toolchain, "build", "--target-dir", str(cache)]
        options = iter(args[offset + 2 :])
        for arg in options:
            if arg == "--":
                break
            key, _, value = arg.partition("=")
            if key in ("-p", "--package"):
                packages.add(value or next(options, ""))
            elif key in ("--cargo-profile", "--target", "--manifest-path", "--config"):
                flag = "--profile" if key == "--cargo-profile" else key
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
                build.extend(["-p", "codex-message-board-mcp", "--bin", "codex-message-board-mcp"])
            commands.append(build)
    commands.append(["cargo", *args])
    print(f"Cargo diagnostics: {log_path}", file=sys.stderr)
    with (
        ownership,
        lock_path.open("a") as lock,
        log_path.open("wb") as log,
    ):
        log.write((json.dumps(inputs, indent=2) + "\n").encode())
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            print(f"Waiting for local Cargo cache: {cache}", file=sys.stderr)
            fcntl.flock(lock, fcntl.LOCK_EX)
        if managed:
            try:
                pruned = prune_caches(cache, lock_path)
            except OSError as error:  # Cleanup must never fail a build.
                pruned = f"stopped: {error}"
            log.write(f"pruned={pruned}\n".encode())
            log.flush()
        for command_args in commands:
            with subprocess.Popen(command_args, env=env, stderr=subprocess.PIPE) as child:
                for chunk in iter(lambda: child.stderr.read1(65536), b""):
                    log.write(chunk)
                    sys.stderr.buffer.write(chunk)
                    sys.stderr.buffer.flush()
                result = child.wait()
            if result:
                break
        if managed:
            lock_path.touch()  # Idle time starts when the build ends.
        log.write(f"\nexit_code={result}\n".encode())
        return result


if __name__ == "__main__":
    raise SystemExit(main())
