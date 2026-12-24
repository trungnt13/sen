import argparse
import gzip
import os
import sys
import tarfile
import tempfile
from pathlib import Path

from sen_release_archives import LINUX_MUSL, PACKAGE_PREFIXES, RELEASE_TARGETS
from sen_release_archives import SINGLE_BINARIES

ROOT = Path(__file__).resolve().parents[2]
os.environ["CODEX_REPO_ROOT"] = str(ROOT)
sys.path.insert(0, str(ROOT / "scripts"))

from codex_package.archive import write_archive
from codex_package.cli import assemble_package, create_parser


def main():
    parser = argparse.ArgumentParser(
        description="Package the six SEN release archives."
    )
    parser.add_argument("target", choices=RELEASE_TARGETS)
    parser.add_argument(
        "release_dir", type=Path, help="Prebuilt Cargo release binaries"
    )
    parser.add_argument("dist", type=Path, help="Directory for the six tar.gz assets")
    args = parser.parse_args()
    dist = args.dist.resolve()
    release_dir = args.release_dir.resolve()
    base_target = args.target.removesuffix("-v3")
    outputs = {
        prefix: dist / f"{prefix}-{args.target}.tar.gz"
        for prefix in (*PACKAGE_PREFIXES.values(), *SINGLE_BINARIES)
    }
    for path in outputs.values():
        if path.exists() or path.is_symlink():
            raise SystemExit(f"Preserving existing archive: {path}")
    dist.mkdir(parents=True, exist_ok=True)

    package_parser = create_parser()
    common = [
        "--target",
        base_target,
        "--cargo-profile",
        "release",
        "--code-mode-host-bin",
        str(release_dir / "codex-code-mode-host"),
        "--exec-server-bin",
        str(release_dir / "codex-exec-server"),
    ]
    if base_target == LINUX_MUSL:
        common.extend(("--bwrap-bin", str(release_dir / "bwrap")))
    if args.target.endswith("-v3"):
        common.extend(("--rg-bin", str(release_dir / "rg")))
    with tempfile.TemporaryDirectory(prefix="sen-release-") as stage:
        packages = {}
        for variant in PACKAGE_PREFIXES:
            packages[variant] = assemble_package(
                package_parser.parse_args(
                    [
                        *common,
                        "--variant",
                        variant,
                        "--entrypoint-bin",
                        str(release_dir / variant),
                        "--package-dir",
                        str(Path(stage) / variant),
                    ]
                )
            )
            if variant == "codex" and "--rg-bin" not in common:
                common.extend(("--rg-bin", str(packages[variant] / "codex-path/rg")))
        for variant, prefix in PACKAGE_PREFIXES.items():
            write_archive(packages[variant], outputs[prefix], force=False)
        for prefix, (binary, member) in SINGLE_BINARIES.items():
            variant = "codex-app-server" if binary == "codex-app-server" else "codex"
            write_binary_archive(
                packages[variant] / "bin" / binary, member, outputs[prefix]
            )
    for path in outputs.values():
        print(f"Created {path} ({path.stat().st_size} bytes)")


def write_binary_archive(binary, member, output):
    info = tarfile.TarInfo(member)
    info.mode = 0o755
    with binary.open("rb") as source, output.open("xb") as raw:
        info.size = os.fstat(source.fileno()).st_size
        with gzip.GzipFile(
            filename="", fileobj=raw, mode="wb", mtime=0, compresslevel=6
        ) as compressed:
            with tarfile.open(fileobj=compressed, mode="w|") as archive:
                archive.addfile(info, source)


if __name__ == "__main__":
    main()
