import os
import subprocess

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


def archive_names(target: str) -> tuple[str, ...]:
    return tuple(
        f"{stem}-{target}.tar.gz"
        for stem in (*PACKAGE_PREFIXES.values(), *SINGLE_BINARIES)
    )


def fork_repository() -> str:
    repository = os.environ["GITHUB_REPOSITORY"]
    if repository != "trungnt13/sen":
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
