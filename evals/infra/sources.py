"""Materialize pinned task inputs during preparation, never during a trial."""

import hashlib
import re
import subprocess
from pathlib import Path
from tempfile import TemporaryDirectory


def bare_repo(path):
    subprocess.run(
        ["git", "init", "-q", "--bare", "--template=", "--object-format=sha1", path],
        check=True,
    )
    return ["git", "-C", path]


def starter_digest(pack, url, commit, work):
    if not re.fullmatch("[0-9a-f]{40}", commit):
        raise SystemExit(f"Expected a full Git commit: {commit}")
    if not pack.exists():
        git = bare_repo(work / "fetch")
        subprocess.run(
            [*git, "fetch", "--depth=1", "--no-tags", "--", url, commit], check=True
        )
        with pack.open("wb") as out:
            subprocess.run(
                [*git, "pack-objects", "--stdout", "--revs"],
                input=f"{commit}\n".encode(),
                stdout=out,
                check=True,
            )

    # Verify the exact objects going into Docker, independent of pack compression.
    repo = work / "verify"
    git = bare_repo(repo)
    with pack.open("rb") as f:
        subprocess.run([*git, "index-pack", "--stdin"], stdin=f, check=True)
    (repo / "shallow").write_text(f"{commit}\n")
    if subprocess.check_output([*git, "fsck", "--full", "--unreachable", commit]):
        raise SystemExit(f"Unexpected objects in {pack}")
    with subprocess.Popen(
        [*git, "cat-file", "--batch-all-objects", "--batch"], stdout=subprocess.PIPE
    ) as proc:
        digest = hashlib.file_digest(proc.stdout, "sha256").hexdigest()
        if proc.wait():
            raise SystemExit(f"Cannot read Git objects from {pack}")
    return digest


def materialize(root, path, url, sha256, *, commit=None):
    target = root / path
    if not target.resolve().is_relative_to(root.resolve()) or target.is_symlink():
        raise SystemExit(f"Invalid task input path: {target}")
    # Stage beside the task's build contexts, not on a separate results volume.
    with TemporaryDirectory(dir=root, prefix=".prepare-") as tmp:
        work = Path(tmp)
        source = target if target.exists() else work / "input"
        try:
            if commit is not None:
                actual = starter_digest(source, url, commit, work)
            else:
                if not source.exists():
                    subprocess.run(
                        ["curl", "-fsSL", "--retry", "3", "-o", source, "--", url],
                        check=True,
                    )
                with source.open("rb") as f:
                    actual = hashlib.file_digest(f, "sha256").hexdigest()
        except subprocess.CalledProcessError as e:
            raise SystemExit(
                f"Cannot prepare {target}. Check the source or remove a corrupt cache file."
            ) from e
        if actual != sha256:
            raise SystemExit(
                f"SHA-256 mismatch for {target}: {actual}. Check the pin and remove any bad cache file."
            )
        if source != target:
            target.parent.mkdir(parents=True, exist_ok=True)
            source.replace(target)


def prepare_sources(root, metadata):
    """Verify task inputs and return Docker arguments for the agent image."""
    for download in metadata.get("downloads", []):
        materialize(root, **download)
    if "starter_sha256" not in metadata:
        return []
    commit = metadata["base_commit_hash"]
    materialize(
        root,
        "environment/starter.pack",
        metadata["repository_url"],
        metadata["starter_sha256"],
        commit=commit,
    )
    return ["--build-arg", f"BASE_COMMIT={commit}"]
