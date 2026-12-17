import os
import subprocess
from functools import cache

FORK_REPOSITORY_ID = 1311776648
MACOS_ARM64 = "aarch64-apple-darwin"
LINUX_MUSL = "x86_64-unknown-linux-musl"
LINUX_MUSL_V3 = f"{LINUX_MUSL}-v3"
RELEASE_TARGETS = (MACOS_ARM64, LINUX_MUSL, LINUX_MUSL_V3)

PACKAGE_PREFIXES = {
    "codex": "sen-package",
    "codex-app-server": "sen-app-server-package",
    "codex-exec-server": "sen-exec-server",
}
SINGLE_BINARIES = {
    "sen": ("codex", "bin/codex"),
    "sen-app-server": ("codex-app-server", "codex-app-server"),
    "sen-code-mode-host": ("codex-code-mode-host", "codex-code-mode-host"),
}


def archive_names(target: str, prefix: str = "sen") -> tuple[str, ...]:
    return tuple(
        f"{prefix}{stem.removeprefix('sen')}-{target}.tar.gz"
        for stem in (*PACKAGE_PREFIXES.values(), *SINGLE_BINARIES)
    )


def fork_repository() -> str:
    repository = os.environ["GITHUB_REPOSITORY"]
    if repository not in {"trungnt13/asm", "trungnt13/sen"}:
        raise ValueError("GITHUB_REPOSITORY must identify the SEN fork")
    canonical = subprocess.check_output(
        ["gh", "api", f"repositories/{FORK_REPOSITORY_ID}", "--jq", ".full_name"],
        text=True,
    ).strip()
    if repository != canonical:
        raise ValueError(
            f"GITHUB_REPOSITORY must use the current SEN fork slug: {canonical}"
        )
    return repository


@cache
def candidate_archive_prefix(revision: str, *, cwd=None) -> str:
    # The packaging script in the immutable candidate identifies its archive contract.
    scripts = {
        f".github/scripts/package-{prefix}-release.py": prefix
        for prefix in ("sen", "asm")
    }
    paths = subprocess.check_output(
        ["git", "ls-tree", "--name-only", revision, "--", *scripts], cwd=cwd, text=True
    ).splitlines()
    if len(paths) != 1:
        raise ValueError("Release source must have exactly one fork archive contract")
    return scripts[paths[0]]
