# /// script
# requires-python = ">=3.11,<3.15"
# dependencies = [
#     "grpcio==1.86.0", "grpcio-tools==1.86.0", "protobuf==7.37.0",
#     "psutil==7.2.2", "typing-extensions==4.16.0"
# ]
# ///
"""Train a Linux x86-64-v3 Code Mode host link order, not a release build.

Apply v8_compact.patch with patch -p1 to a private copy of the Bazel V8 tree.
Build the musl sandbox pair with --override_repository=v8=ABSOLUTE_COPY and
--copt=-march=x86-64-v3. Rebuild the snapshot; do not mix stock objects into it.

From a trusted extracted LLD --reproduce host link using that archive, run:
    uv run --script /repo/scripts/pgo/v8_layout.py ld.lld @response.txt > v8.order
Append --symbol-ordering-file=v8.order --no-warn-symbol-ordering to the normal
link. Only the disposable training links use padding. Retrain if inputs change.
"""

import asyncio
import random
import struct
import subprocess
import sys
import tempfile
from collections import Counter
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "evals/v8"))
import run

PHASES = [
    ["tiny"],
    ["command", "parallel_mixed", "search_parallel", "yield_resume"],
    ["agent_swarm", "gc_cliff"],
    ["rows", "save", "load", "input"],
    ["loop", "arithmetic"],
]
SIZES = {"agent_swarm": 8, "gc_cliff": "2m"}
PAGE = 4096


def resident(proc, binary):
    pages = set()
    with (proc / "pagemap").open("rb") as table:
        for row in (proc / "maps").read_text().splitlines():
            if not row.endswith(f" {binary}"):
                continue
            region, perms, offset, *_ = row.split()
            lo, hi = (int(addr, 16) for addr in region.split("-"))
            if int(offset, 16) == 0:
                base = lo
            if "x" not in perms:
                continue
            table.seek(lo // PAGE * 8)
            entries = struct.iter_unpack("Q", table.read((hi - lo) // PAGE * 8))
            pages.update(
                (lo - base) // PAGE + i
                for i, (entry,) in enumerate(entries)
                if entry >> 63
            )
    if not pages:
        raise RuntimeError("No executable pages found for the PIE host")
    return pages


async def train(directory, linker):
    binary = directory / "host"
    layout = directory / "train.ld"
    layout.write_text(
        "SECTIONS { .probe : SUBALIGN(16384) { *(.text.*) } } INSERT BEFORE .text;"
    )
    order = directory / "shuffle"
    link_map = directory / "host.map"

    def link(*flags):
        subprocess.run(
            [*linker, "-o", binary, "--no-demangle", f"-Map={link_map}", *flags],
            stdout=sys.stderr,
            check=True,
        )
        with link_map.open() as lines:
            return [
                (
                    int(line.split()[0], 16) // PAGE,
                    line.split(":(.text.")[-1].strip()[:-1],
                )
                for line in lines
                if ":(.text." in line
            ]

    names = list(dict.fromkeys(name for _, name in link()))
    scores = [Counter() for _ in range(len(PHASES) + 1)]
    # Shuffle neighbors to distinguish consistently resident code from incidental
    # page faults. Keep original link order within each first-use phase.
    for seed in range(1, 15):
        shuffled = names.copy()
        random.Random(seed).shuffle(shuffled)
        order.write_text("\n".join(shuffled) + "\n")
        sections = link(
            f"--script={layout}",
            f"--symbol-ordering-file={order}",
            "--no-warn-symbol-ordering",
        )
        async with run.host(binary.resolve()) as (stub, process):
            proc = Path("/proc") / str(process.pid)
            for score, phase in zip(scores, [[], *PHASES], strict=True):
                for case in phase:
                    rec = run.Recorder([process], case)
                    if case in SIZES:
                        await run.swarm(
                            rec, [stub], SIZES[case], smoke=True, seconds=120
                        )
                    else:
                        await run.core(rec, stub, smoke=True)
                if phase:
                    await asyncio.sleep(0.035)
                pages = resident(proc, binary.resolve())
                score.update({name for page, name in sections if page in pages})

    remaining = dict.fromkeys(names)
    for score in scores:
        for name in list(remaining):
            if score[name] >= 12:
                print(name)
                del remaining[name]
    if len(remaining) == len(names):
        raise RuntimeError("No repeatable function sections in LLD map")


if __name__ == "__main__":
    if len(sys.argv) < 3:
        sys.exit(__doc__)
    with tempfile.TemporaryDirectory(dir=".") as scratch:
        asyncio.run(
            train(Path(scratch).resolve().relative_to(Path.cwd()), sys.argv[1:])
        )
