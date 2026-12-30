"""Materialize pinned task inputs during preparation, never during a trial."""

import hashlib
import subprocess
from pathlib import Path
from tempfile import TemporaryDirectory


def materialize(root, path, url, sha256):
    target = root / path
    if not target.resolve().is_relative_to(root.resolve()) or target.is_symlink():
        raise SystemExit(f"Invalid task input path: {target}")
    # Stage beside the task's build contexts, not on a separate results volume.
    with TemporaryDirectory(dir=root, prefix=".prepare-") as tmp:
        source = target if target.exists() else Path(tmp) / "input"
        try:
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
    """Fetch missing task inputs and verify all of them."""
    for download in metadata.get("downloads", []):
        materialize(root, **download)
