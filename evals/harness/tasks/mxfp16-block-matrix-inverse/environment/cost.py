"""Report deterministic cache-model cost for one inverse invocation."""

import argparse
import subprocess
import tempfile
from pathlib import Path

SIZES = (256, 512, 1024)
PROFILE = "cachegrind.out.%p"


def command(executable, size, report):
    return [
        "/usr/bin/valgrind",
        "--tool=cachegrind",
        "--cache-sim=yes",
        "--trace-children=yes",
        "--I1=32768,8,64",
        "--D1=32768,8,64",
        "--LL=524288,8,64",
        "--cachegrind-out-file=" + str(report),
        executable,
        str(size),
    ]


def single_report(folder):
    matches = list(folder.glob("cachegrind.out.*"))
    if len(matches) != 1:
        raise ValueError(f"expected one Cachegrind report, found {len(matches)}")
    return matches[0]


def cost(lines):
    """Combine fetches and simulated cache misses from one Cachegrind report."""
    rows = {}
    for line in lines:
        if line.startswith(("events:", "summary:")):
            kind, values = line.split(":", 1)
            if kind in rows:
                raise ValueError(f"multiple Cachegrind {kind} rows")
            rows[kind] = values.split()
    counts = dict(zip(rows["events"], map(int, rows["summary"]), strict=True))
    if counts["Ir"] <= 0 or any(value < 0 for value in counts.values()):
        raise ValueError("invalid Cachegrind counts")
    l1_misses = sum(counts[name] for name in ("I1mr", "D1mr", "D1mw"))
    last_level_misses = sum(counts[name] for name in ("ILmr", "DLmr", "DLmw"))
    return counts["Ir"] + 10 * l1_misses + 40 * last_level_misses


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("executable", type=Path)
    parser.add_argument("size", type=int, choices=SIZES)
    options = parser.parse_args()
    with tempfile.TemporaryDirectory() as work:
        subprocess.run(
            command(
                options.executable.resolve(strict=True),
                options.size,
                Path(work) / PROFILE,
            ),
            check=True,
            timeout=90,
        )
        with single_report(Path(work)).open() as lines:
            print(f"N={options.size} cost={cost(lines)}")
