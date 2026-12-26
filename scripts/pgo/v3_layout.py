#!/usr/bin/env python3
"""Order symbols in an unstripped x86-64 static ELF from QEMU `-d in_asm` traces.

Pass SCENARIO=TRACE arguments in priority order. Repeated scenario names merge
coverage, not votes. Translated-PC coverage is not native execution frequency.
"""

import argparse
import bisect
import json
import re
import struct
import subprocess
from collections import defaultdict
from pathlib import Path

EXCLUDED = (".", "_ZL", "OUTLINED_FUNCTION_")
NATIVE_CLONE = re.compile(r"\.(?:constprop|isra|llvm|lto_priv|part)\.\d+(?:\.|$)")


def symbols(binary):
    groups, addresses = defaultdict(list), defaultdict(set)
    cmd = ["llvm-nm", "-n", "-S", "--defined-only", binary]
    for row in subprocess.check_output(cmd, text=True).splitlines():
        parts = row.split(maxsplit=3)
        if len(parts) != 4:
            continue
        addr, size, kind, name = parts
        address = int(addr, 16)
        addresses[name].add(address)
        if kind in ("t", "T", "w", "W") and (length := int(size, 16)):
            groups[address].append((length, name))
    starts = sorted(groups)
    ends, aliases = [], []
    for addr in starts:
        ends.append(addr + max(length for length, _ in groups[addr]))
        # A rebuild can keep a different symbol for the same folded code.
        aliases.append(
            tuple(
                name
                for _, name in groups[addr]
                if len(addresses[name]) == 1
                and not name.startswith(EXCLUDED)
                and (name.startswith("_R") or not NATIVE_CLONE.search(name))
            )
        )
    return starts, ends, aliases


def coverage(trace, entry, starts, ends):
    base = None
    found = set()
    translated = missed = 0
    with trace.open("rb") as source:
        for line in source:
            if not line.startswith(b"0x") or b":" not in line:
                continue
            pc = int(line.partition(b":")[0], 16)
            if base is None:
                base = pc - entry  # First translated PC is the static ELF entry.
            pc -= base
            index = bisect.bisect_right(starts, pc) - 1
            translated += 1
            if index < 0 or pc >= ends[index]:
                missed += 1
            else:
                found.add(index)
    if len(found) < 1000 or missed * 10 > translated:
        raise ValueError(
            f"{trace}: only {len(found)} symbols, {missed}/{translated} unmatched PCs"
        )
    return found, translated, missed


def write_order(binary, output, traces):
    with binary.open("rb") as source:
        header = source.read(64)
    if (
        len(header) < 64
        or header[:6] != b"\x7fELF\x02\x01"
        or header[18:20] != b"\x3e\x00"
    ):
        raise ValueError(f"Expected a little-endian x86-64 ELF: {binary}")
    (entry,) = struct.unpack_from("<Q", header, 24)
    starts, ends, aliases = symbols(binary)
    membership, stats = defaultdict(set), {}
    scenarios = range(len(traces))
    for scenario, (case, paths) in enumerate(traces.items()):
        union = set()
        translated = missed = 0
        for path in paths:
            found, count, unmatched = coverage(path, entry, starts, ends)
            union.update(found)
            translated += count
            missed += unmatched
        for index in union:
            membership[index].add(scenario)
        stats[case] = {
            "symbols": len(union),
            "translated_pcs": translated,
            "unmatched_pcs": missed,
        }

    def priority(index):
        used = membership[index]
        return (
            len(used) != len(scenarios),
            min(used),
            -len(used),
            tuple(case not in used for case in scenarios),
            starts[index],
        )

    ranked = [i for i in sorted(membership, key=priority) if aliases[i]]
    if len(ranked) < 1000:
        raise ValueError(
            f"Only {len(ranked)} unambiguous orderable addresses in {binary}"
        )
    order = dict.fromkeys(name for i in ranked for name in aliases[i])
    with output.open("x") as file:
        file.write("\n".join(order) + "\n")
    print(
        json.dumps(
            {"output": str(output), "ordered": len(order), "scenarios": stats}, indent=2
        )
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("order", type=Path)
    parser.add_argument("traces", nargs="+", metavar="SCENARIO=TRACE")
    args = parser.parse_args()
    traces = defaultdict(list)
    for item in args.traces:
        case, sep, path = item.partition("=")
        if not case or not sep or not Path(path).is_file():
            parser.error(f"Expected SCENARIO=existing-trace: {item}")
        traces[case].append(Path(path))
    write_order(args.binary, args.order, traces)


if __name__ == "__main__":
    main()
