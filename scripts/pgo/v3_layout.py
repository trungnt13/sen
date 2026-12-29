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
from collections import Counter, defaultdict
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
    found = Counter()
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
                found[index] += 1
    if len(found) < 1000 or missed * 10 > translated:
        raise ValueError(
            f"{trace}: only {len(found)} symbols, {missed}/{translated} unmatched PCs"
        )
    return found, translated, missed


def write_blocks(binary, output, traces, entry, readobj):
    """Emit LLVM basic-block clusters for a matching unsplit build."""
    # A translated run can cross a machine block boundary without another PC
    # line. Include all instruction bytes, not just the first one.
    starts, ends, _ = symbols(binary)
    headers = subprocess.check_output(
        [readobj, "--elf-output-style=JSON", "--program-headers", binary]
    )
    # The static v3 executable has one executable load segment. PC coverage
    # alone can accept a different build with similarly dense code.
    [text] = [
        segment
        for item in json.loads(headers)[0]["ProgramHeaders"]
        if (segment := item["ProgramHeader"])["Type"]["Name"] == "PT_LOAD"
        and segment["Flags"]["Value"] & 1
    ]
    with binary.open("rb") as source:
        source.seek(text["Offset"])
        code = source.read(text["FileSize"])
    seen = set()
    for paths in traces.values():
        for path in paths:
            coverage(path, entry, starts, ends)
            base = None
            translated = pending = False
            with path.open("rb") as source:
                for line in source:
                    if line.startswith(b"0x"):
                        if pending:
                            raise ValueError(
                                f"{path}: missing OBJD-T instruction bytes"
                            )
                        pc = int(line.partition(b":")[0], 16)
                        if base is None:
                            base = pc - entry
                        pc -= base
                        pending = 0 <= pc - text["VirtualAddress"] < len(code)
                    elif line.startswith(b"OBJD-T: "):
                        raw = bytes.fromhex(line[8:].decode())
                        if base is None or not raw:
                            raise ValueError(f"{path}: invalid instruction bytes")
                        offset = pc - text["VirtualAddress"]
                        # QEMU also logs code outside this ELF, such as the vDSO.
                        if 0 <= offset < len(code):
                            if code[offset : offset + len(raw)] != raw:
                                raise ValueError(
                                    f"{path}: code mismatch at {pc:#x} in {binary}"
                                )
                            pending = False
                            translated = True
                            seen.update(range(pc, pc + len(raw)))
                        pc += len(raw)
            if pending or not translated:
                raise ValueError(f"{path}: missing OBJD-T instruction bytes")
    data = subprocess.check_output(
        [readobj, "--elf-output-style=JSON", "--bb-addr-map", binary]
    )
    clusters = []
    for item in json.loads(data)[0].get("BBAddrMap", []):
        function = item["Function"]
        name, start = function["Name"], function["At"]
        ranges = function["BB Ranges"]
        if not name.startswith("_R") or start not in seen or len(ranges) != 1:
            continue
        blocks = ranges[0]["BB Entries"]
        if not blocks or blocks[-1]["Offset"] + blocks[-1]["Size"] < 128:
            continue
        hot = []
        cold_bytes = 0
        for block in blocks:
            pc = start + block["Offset"]
            if not seen.isdisjoint(range(pc, pc + block["Size"])):
                hot.append(block["ID"])
            else:
                cold_bytes += block["Size"]
        # Avoid extra jumps for tiny fragments. Keep the original block order.
        if cold_bytes >= 64 and hot and hot[0] == 0:
            clusters.append(f"!{name}\n!!{' '.join(map(str, hot))}\n")
    if not clusters:
        raise ValueError("No matching blocks; check the training build and traces")
    with output.open("x") as file:
        file.writelines(clusters)


def write_order(binary, output, traces, readobj=None, bound_order=None):
    with binary.open("rb") as source:
        header = source.read(64)
    if (
        len(header) < 64
        or header[:6] != b"\x7fELF\x02\x01"
        or header[18:20] != b"\x3e\x00"
    ):
        raise ValueError(f"Expected a little-endian x86-64 ELF: {binary}")
    (entry,) = struct.unpack_from("<Q", header, 24)
    if readobj is not None:
        return write_blocks(binary, output, traces, entry, readobj)
    starts, ends, aliases = symbols(binary)
    bound = set(bound_order.read_text().split()) if bound_order else None

    def placement(counts):
        if bound is None:
            return {}
        # LLD can fold aliases. Any placed name covers that address, once.
        orderable = [i for i in counts if aliases[i]]
        missing = [i for i in orderable if bound.isdisjoint(aliases[i])]
        return {
            "orderable_addresses": len(orderable),
            "unlisted_addresses": len(missing),
            "orderable_pcs": sum(counts[i] for i in orderable),
            "unlisted_pcs": sum(counts[i] for i in missing),
            "unlisted_function_bytes": sum(ends[i] - starts[i] for i in missing),
        }

    membership, stats = defaultdict(set), {}
    total = Counter()
    scenarios = range(len(traces))
    for scenario, (case, paths) in enumerate(traces.items()):
        union = Counter()
        translated = missed = 0
        for path in paths:
            found, count, unmatched = coverage(path, entry, starts, ends)
            union.update(found)
            translated += count
            missed += unmatched
        total.update(union)
        for index in union:
            membership[index].add(scenario)
        stats[case] = {
            "symbols": len(union),
            "translated_pcs": translated,
            "unmatched_pcs": missed,
            **placement(union),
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
            {
                "output": str(output),
                "ordered": len(order),
                **placement(total),
                "scenarios": stats,
            },
            indent=2,
        )
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("order", type=Path)
    parser.add_argument("traces", nargs="+", metavar="SCENARIO=TRACE")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument(
        "--bound-order", type=Path, help="Resolved symbol order for this exact binary"
    )
    mode.add_argument(
        "--blocks",
        metavar="LLVM_READOBJ",
        help="Write block clusters instead of a function order",
    )
    args = parser.parse_args()
    traces = defaultdict(list)
    for item in args.traces:
        case, sep, path = item.partition("=")
        if not case or not sep or not Path(path).is_file():
            parser.error(f"Expected SCENARIO=existing-trace: {item}")
        traces[case].append(Path(path))
    write_order(args.binary, args.order, traces, args.blocks, args.bound_order)


if __name__ == "__main__":
    main()
