import argparse
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import time
import tomllib
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

from sen_release_archives import LINUX_MUSL, PACKAGE_PREFIXES, RELEASE_TARGETS
from sen_release_archives import SINGLE_BINARIES

repo_root = Path(__file__).resolve().parents[2]
os.environ.setdefault("CODEX_REPO_ROOT", str(repo_root))
sys.path.insert(0, str(repo_root / "scripts"))

from codex_package.layout import validate_package_dir
from codex_package.targets import PACKAGE_VARIANTS
from codex_package.targets import TARGET_SPECS


def main():
    parser = argparse.ArgumentParser(description="Verify the six SEN release archives.")
    parser.add_argument("dist", type=Path)
    parser.add_argument("target", choices=RELEASE_TARGETS)
    parser.add_argument("--inspect-only", action="store_true")
    args = parser.parse_args()
    archives = {
        prefix: args.dist / f"{prefix}-{args.target}.tar.gz"
        for prefix in (*PACKAGE_PREFIXES.values(), *SINGLE_BINARIES)
    }
    if {path.name for path in args.dist.glob("*.tar.gz")} != {
        path.name for path in archives.values()
    }:
        raise SystemExit(f"Expected exactly six {args.target} archives in {args.dist}")
    version = tomllib.loads((repo_root / "codex-rs/Cargo.toml").read_text())[
        "workspace"
    ]["package"]["version"]
    executable_hashes = {}
    for variant, prefix in PACKAGE_PREFIXES.items():
        for executable, digest in smoke_package(
            archives[prefix], args.target, variant, version, args.inspect_only
        ).items():
            if executable_hashes.setdefault(executable, digest) != digest:
                raise SystemExit(f"{executable} differs between packages")
    for prefix, (binary, member) in SINGLE_BINARIES.items():
        smoke_single(
            archives[prefix],
            member,
            binary,
            executable_hashes[f"bin/{binary}"],
            args.target,
            version,
            args.inspect_only,
        )


def smoke_package(archive_path, release_target, variant, version, inspect_only):
    target = release_target.removesuffix("-v3")
    spec = TARGET_SPECS[target]
    required_dirs = {"bin", "codex-resources", "codex-path"}
    executables = {f"bin/{variant}", "codex-path/rg"}
    if variant != "codex-exec-server":
        executables.update({"bin/codex-code-mode-host", "bin/codex-exec-server"})
    if spec.is_linux:
        executables.add("codex-resources/bwrap")
    required_files = executables | {"codex-package.json"}
    with tarfile.open(archive_path, "r:gz") as archive:
        members = archive.getmembers()
        if (
            {member.name for member in members} != required_dirs | required_files
            or len(members) != len(required_dirs | required_files)
            or any(
                not member.isdir()
                if member.name in required_dirs
                else (
                    not member.isfile()
                    or member.size == 0
                    or (member.name in executables and not member.mode & 0o111)
                )
                for member in members
            )
            or any(
                member.name == "codex-package.json" and member.size > 4096
                for member in members
            )
        ):
            raise SystemExit(f"Invalid package archive: {archive_path}")
        with tempfile.TemporaryDirectory() as temporary_dir:
            package = Path(temporary_dir)
            # Only exact regular files and directories above can reach extraction.
            for member in members:
                path = package / member.name
                if member.isdir():
                    path.mkdir(parents=True, exist_ok=True)
                else:
                    path.parent.mkdir(parents=True, exist_ok=True)
                    with (
                        archive.extractfile(member) as source,
                        path.open("wb") as output,
                    ):
                        shutil.copyfileobj(source, output)
                    os.chmod(path, member.mode & 0o777)
            validate_package_dir(package, PACKAGE_VARIANTS[variant], spec)
            metadata_fields = json.loads(
                (package / "codex-package.json").read_text(), object_pairs_hook=list
            )
            expected_metadata = {
                "layoutVersion": 1,
                "version": version,
                "target": target,
                "variant": variant,
                "entrypoint": f"bin/{variant}",
                "execServer": "bin/codex-exec-server",
                "resourcesDir": "codex-resources",
                "pathDir": "codex-path",
            }
            if (
                len(metadata_fields) != len(expected_metadata)
                or dict(metadata_fields) != expected_metadata
                or type(dict(metadata_fields)["layoutVersion"]) is not int
            ):
                raise SystemExit(
                    "Package metadata does not match the candidate contract"
                )
            if not inspect_only:
                smoke_resources(package, executables, spec.is_linux)
            executable_hashes = {}
            for name in sorted(executables):
                with (package / name).open("rb") as source:
                    executable_hashes[name] = hashlib.file_digest(
                        source, "sha256"
                    ).hexdigest()
                if not inspect_only and name.startswith("bin/"):
                    smoke_executable(
                        package / name, Path(name).name, release_target, version
                    )
            if not inspect_only and variant == "codex-app-server":
                smoke_headless_stdio(package)
                if release_target == LINUX_MUSL and os.getenv("SEN_SMOKE_QEMU"):
                    # Strip qemu64 to the x86-64 baseline, then check two pre-BMI2 CPUs.
                    baseline = "qemu64,-sse3,-cx16,-lahf-lm,-svm"
                    for cpu in (baseline, "Nehalem", "SandyBridge"):
                        smoke_headless_stdio(package, cpu=cpu)
            print(
                f"archive={archive_path} bytes={archive_path.stat().st_size} version={version} package=complete"
            )
            return executable_hashes


def smoke_single(archive_path, member, binary, digest, target, version, inspect_only):
    with tempfile.TemporaryDirectory() as temporary_dir:
        path = Path(temporary_dir) / member
        with tarfile.open(archive_path, "r:gz") as archive:
            entry = archive.next()
            if (
                entry is None
                or entry.name != member
                or not entry.isfile()
                or entry.mode != 0o755
                or entry.size == 0
            ):
                raise SystemExit(f"Invalid single-binary archive: {archive_path}")
            with archive.extractfile(entry) as source:
                if inspect_only:
                    actual = hashlib.file_digest(source, "sha256").hexdigest()
                else:
                    path.parent.mkdir(parents=True, exist_ok=True)
                    with path.open("wb") as output:
                        shutil.copyfileobj(source, output)
                    with path.open("rb") as extracted:
                        actual = hashlib.file_digest(extracted, "sha256").hexdigest()
            if archive.next() is not None:
                raise SystemExit(
                    f"Extra member in single-binary archive: {archive_path}"
                )
        if actual != digest:
            raise SystemExit(f"{archive_path} does not match {binary} in its package")
        if not inspect_only:
            path.chmod(0o755)
            smoke_executable(path, binary, target, version)
        print(
            f"archive={archive_path} bytes={archive_path.stat().st_size} binary_bytes={entry.size} matches_package=yes"
        )


def smoke_executable(executable, binary, target, version):
    expected_name = binary
    if binary == "codex":
        expected_name = {
            LINUX_MUSL: "sen (PGO)",
            f"{LINUX_MUSL}-v3": "sen (x86-64-v3, PGO)",
        }.get(target, "sen")
    if binary != "codex-code-mode-host":
        reported_version = subprocess.check_output(
            [executable, "--version"], text=True, timeout=30
        ).strip()
        if reported_version != f"{expected_name} {version}":
            raise SystemExit(
                f"Wrong version for {binary}: {reported_version}; expected {expected_name} {version}"
            )
    output = subprocess.check_output([executable, "--help"], text=True, timeout=30)
    if not any(line.startswith("Usage:") for line in output.splitlines()):
        raise SystemExit(f"{binary} help lacks Usage")
    print(f"binary={binary} bytes={executable.stat().st_size} help=ok")


def smoke_headless_stdio(package, *, cpu=None):
    command = [package / "bin/codex-app-server", "-c", "analytics.enabled=false"]
    if cpu:
        print(f"Checking portable app-server on {cpu}", flush=True)
        # Set argv[0] up front: re-executing /proc/self/exe can restart QEMU instead.
        command = [os.environ["SEN_SMOKE_QEMU"], "-cpu", cpu, "-0", "sen", *command]
    with tempfile.TemporaryDirectory() as temporary_dir:
        workspace = Path(temporary_dir).resolve()
        home, temp = workspace / "home", workspace / "tmp"
        home.mkdir()
        temp.mkdir()
        environment = {
            "HOME": str(home),
            "CODEX_HOME": str(home),
            "TMPDIR": str(temp),
            "PATH": "/usr/bin:/bin",
        }
        with (
            ThreadPoolExecutor(max_workers=1) as reader,
            subprocess.Popen(
                command,
                cwd=workspace,
                env=environment,
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                text=True,
            ) as process,
        ):

            def send(message):
                process.stdin.write(json.dumps(message) + "\n")
                process.stdin.flush()

            def read_result(request_id):
                deadline = time.monotonic() + 30
                while True:
                    line = reader.submit(process.stdout.readline).result(
                        timeout=max(0, deadline - time.monotonic())
                    )
                    if not line:
                        raise SystemExit(
                            "Headless app-server closed its JSON-RPC stream"
                        )
                    response = json.loads(line)
                    if response.get("id") == request_id:
                        if "result" not in response:
                            raise SystemExit(
                                f"Headless app-server RPC failed: {response}"
                            )
                        return response["result"]

            try:
                send(
                    {
                        "id": 1,
                        "method": "initialize",
                        "params": {
                            "clientInfo": {"name": "sen-package-smoke", "version": "1"},
                        },
                    }
                )
                initialized = read_result(1)
                if initialized["codexHome"] != str(home):
                    raise SystemExit(
                        "Headless app-server did not use the isolated CODEX_HOME"
                    )
                if cpu:
                    if not initialized.get("userAgent"):
                        raise SystemExit(f"Missing app-server user agent on {cpu}")
                    process.stdin.close()
                    if process.wait(timeout=30) != 0:
                        raise SystemExit(f"App-server shutdown failed on {cpu}")
                    return
                send({"method": "initialized"})
                # This known read-only command also runs in build containers without mount namespaces.
                send(
                    {
                        "id": 2,
                        "method": "command/exec",
                        "params": {
                            "command": [
                                "/bin/sh",
                                "-c",
                                "command -v rg && rg --version",
                            ],
                            "sandboxPolicy": {"type": "externalSandbox"},
                            "timeoutMs": 15000,
                        },
                    }
                )
                result = read_result(2)
                lines = result["stdout"].splitlines()
                if (
                    result["exitCode"] != 0
                    or len(lines) < 2
                    or Path(lines[0]).resolve() != (package / "codex-path/rg").resolve()
                    or not lines[1].startswith("ripgrep ")
                ):
                    raise SystemExit(
                        f"Headless app-server did not run its bundled ripgrep: {result}"
                    )
                process.stdin.close()
                if process.wait(timeout=30) != 0:
                    raise SystemExit("Headless app-server did not shut down cleanly")
            finally:
                if process.poll() is None:
                    process.kill()
    print("headless=stdio-initialized shell=bundled-ripgrep")


def smoke_resources(package, executables, is_linux):
    if is_linux:
        for name in sorted(executables):
            executable = package / name
            headers = subprocess.check_output(
                [
                    "readelf",
                    "--file-header",
                    "--program-headers",
                    "--wide",
                    executable,
                ],
                text=True,
            )
            if not all(
                value in headers for value in ("ELF64", "Advanced Micro Devices X86-64")
            ):
                raise SystemExit(f"{name} is not an expected x86_64 executable")
            versions = subprocess.check_output(
                ["readelf", "--version-info", "--wide", executable], text=True
            )
            glibc_versions = set(re.findall(r"Name: (GLIBC_\S+)", versions))
            dependencies = subprocess.check_output(
                ["readelf", "--dynamic", "--wide", executable], text=True
            )
            libraries = re.findall(r"\(NEEDED\).*?\[(.*?)\]", dependencies)
            if re.search(r"\bINTERP\b", headers) or libraries or glibc_versions:
                raise SystemExit(f"{name} is not static")
            print(f"{name} glibc_versions={sorted(glibc_versions)} needed={libraries}")
    else:
        for name in sorted(executables):
            architectures = subprocess.check_output(
                ["lipo", "-archs", package / name], text=True, timeout=30
            ).split()
            if "arm64" not in architectures:
                raise SystemExit(f"{name} lacks native arm64 code")
    subprocess.run([package / "codex-path/rg", "--version"], check=True, timeout=30)
    if is_linux:
        output = subprocess.check_output(
            [package / "codex-resources/bwrap", "--help"], text=True, timeout=30
        )
        if not all(option in output for option in ("--argv0", "--perms", "--as-pid-1")):
            raise SystemExit("Bundled Bubblewrap lacks required sandbox options")


if __name__ == "__main__":
    main()
