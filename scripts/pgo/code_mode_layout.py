#!/usr/bin/env python3
r"""Relink a local musl-v3 Code Mode host using native code coverage.

Use only a trusted, unpacked LLD_REPRODUCE capture of the final host link.
Set LLD_REPRODUCE to an absolute .tar path for that link alone. Unset it
before replay. Do not share a capture path between Cargo link jobs.
Run on Linux x86-64 with the same ld.lld, plus llvm-nm and qemu-x86_64.
Example (from the checkout root, with the original host and capture):

    python3 scripts/pgo/code_mode_layout.py HOST link out -- \
        uv run --script evals/v8/run.py --baseline {host} --smoke \
        --cases command_dynamic parallel_dynamic search_then_call rows save timer interleave arithmetic

The workload must launch {host} as the Code Mode helper. Its timings under
emulation are meaningless. Compare out/host natively on held-out workloads.
Keep the order file: the JIT and thread scheduling can vary across captures.
"""

import argparse
import bisect
import filecmp
import hashlib
import os
import shlex
import shutil
import struct
import subprocess
from collections import Counter
from pathlib import Path
from tempfile import TemporaryDirectory


def symbol_order(binary, traces):
    # Each trace starts at the PIE entry point, not at a fixed load address.
    with binary.open("rb") as f:
        entry = struct.unpack_from("<Q", f.read(64), 24)[0]
    table = subprocess.check_output(
        ["llvm-nm", "-n", "-S", "--defined-only", binary], text=True
    )
    starts, ends, names = [], [], []
    for line in table.splitlines():
        match line.split():
            case [addr, size, "t" | "T" | "W" | "w", name]:
                start, length = int(addr, 16), int(size, 16)
                if length and (not starts or start != starts[-1]):
                    starts.append(start)
                    ends.append(start + length)
                    names.append(name)

    # Count a function at most once per process. Long loops and large
    # functions must not outweigh code that every small session needs.
    coverage = Counter()
    for trace in traces:
        seen = set()
        base = None
        with trace.open("rb") as f:
            for line in f:
                if not line.startswith(b"0x"):
                    continue
                pc = int(line.partition(b":")[0], 16)
                if base is None:
                    base = pc - entry
                pc -= base
                i = bisect.bisect_right(starts, pc) - 1
                if i >= 0 and pc < ends[i]:
                    seen.add(i)
        if not seen:
            raise ValueError(f"No host code in {trace}")
        coverage.update(seen)
    if not coverage:
        raise ValueError("Workload did not run the training host")
    # Keep the original address order within equally common groups.
    ranked = sorted(coverage, key=lambda i: (-coverage[i], i))
    # LLD matches by name across object files. Skip assembler labels and
    # file-local C++ names, which can also name unrelated discarded sections.
    return dict.fromkeys(
        names[i] for i in ranked if not names[i].startswith((".", "_ZL"))
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("original", type=Path)
    parser.add_argument("capture", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("workload", nargs="+")
    args = parser.parse_args()
    if "{host}" not in args.workload:
        parser.error("Pass {host} as a workload argument")
    qemu = shutil.which("qemu-x86_64")
    if not qemu:
        parser.error("Install qemu-x86_64 first")
    if "LLD_REPRODUCE" in os.environ:
        parser.error("Unset LLD_REPRODUCE before replay")
    out = args.output.resolve()
    out.mkdir(mode=0o700)
    capture = args.capture.resolve()
    # LLD captures use --chroot . and name the original output. Override
    # that path on every link and keep the unstripped copy private.
    with TemporaryDirectory(dir=capture) as tmp:
        work = Path(tmp)
        local = work.name
        link = ["ld.lld", "@response.txt", "-o", f"{local}/host"]
        subprocess.run(link, cwd=capture, check=True)
        if not filecmp.cmp(work / "host", args.original, shallow=False):
            raise ValueError("Original link did not reproduce byte-for-byte")
        response = (capture / "response.txt").read_text().splitlines()
        response.remove("--strip-all")
        (work / "symbols.rsp").write_text("\n".join(response) + "\n")
        subprocess.run(
            ["ld.lld", f"@{local}/symbols.rsp", "-o", f"{local}/symbols"],
            cwd=capture,
            check=True,
        )
        runner = work / "train"
        cmd = shlex.join(
            [
                qemu,
                "-cpu",
                "max",
                "-0",
                "sen-code-mode-host",
                "-d",
                "in_asm",
                "-D",
                str(work / "trace.%d"),
                str(work / "host"),
            ]
        )
        runner.write_text(f'#!/bin/sh\nexec {cmd} "$@"\n')
        runner.chmod(0o700)
        subprocess.run(
            [runner if arg == "{host}" else arg for arg in args.workload], check=True
        )

        order = symbol_order(work / "symbols", work.glob("trace.*"))
        (work / "order").write_text("\n".join(order) + "\n")
        subprocess.run(
            [*link, f"--symbol-ordering-file={local}/order"], cwd=capture, check=True
        )
        elf = subprocess.check_output(
            ["readelf", "-hlWd", work / "host"],
            text=True,
            env={**os.environ, "LC_ALL": "C"},
        )
        if not all(
            key in elf
            for key in ("Position-Independent Executable", "GNU_RELRO", "(RELRSZ)")
        ) or any(key in elf for key in (" INTERP ", "(NEEDED)")):
            raise ValueError("Expected static PIE with RELRO and RELR")
        for name in ("order", "host"):
            shutil.copy(work / name, out / name)
        for file in (args.original, out / "order", out / "host"):
            with file.open("rb") as f:
                print(hashlib.file_digest(f, "sha256").hexdigest(), file)


if __name__ == "__main__":
    main()
