#!/usr/bin/env python3
"""Link one v3 executable: outline cold code, order hot code, drop unwind tables."""

import gzip
import os
import re
import string
import subprocess
import sys
from collections import defaultdict
from itertools import chain
from pathlib import Path

HERE = Path(__file__).parent
# Protecting every listed function from the outliner makes the CLI larger. The
# lists are ranked, so the first ones cover the frequent code.
PROTECTED = 22_197


def crate(symbol):
    """Name the crate that compiled a generic function; demanglers leave it out.

    It is the last path in a Rust v0 name, or a base-62 offset to an earlier one.
    """
    if back := re.search(r"B([0-9a-zA-Z]*)_$", symbol):
        offset = 0
        for digit in back[1]:
            offset = offset * 62 + (string.digits + string.ascii_letters).index(digit)
        root = symbol[2 + offset + bool(back[1]) :]
        name = re.match(r"Cs[0-9a-zA-Z]+_(\d+)_?", root)
        return name and root[name.end() :][: int(name[1])]
    name = re.search(r".*Cs[0-9a-zA-Z]+_\d+_?(\w+)$", symbol)
    return name and name[1]


def stable_names(symbols):
    """Drop what changes between builds: crate hashes and LLVM's number suffixes."""
    plain = [re.sub(r"(\.llvm\.\d+|\.\d+)+$", "", symbol) for symbol in symbols]
    # Removing a hash from the mangled name would break its byte offsets.
    result = subprocess.run(
        ["c++filt", "-i", "-s", "rust"],
        input="\n".join(plain) + "\n",
        capture_output=True,
        text=True,
        check=True,
    )
    readable = result.stdout.splitlines()
    return dict(zip(symbols, zip(readable, map(crate, plain)), strict=True))


def bind(names, defined):
    """Match pinned Rust names to this build. A changed name selects every likely successor.

    C and C++ names stay as they are. Their objects are not known here, so the
    returned match count covers Rust names only.

    LLVM keeps one of several identical functions, and which crate it comes from
    varies. So a name without a match in its own crate selects those of all others.
    """
    successors = defaultdict(list)
    for symbol, key in stable_names(
        sorted(s for s in defined if s.startswith("_R"))
    ).items():
        successors[key].append(symbol)
        successors[key[0]].append(symbol)
    changed = stable_names(
        [s for s in names if s.startswith("_R") and s not in defined]
    )
    matches = [
        (successors[changed[s]] or successors[changed[s][0]]) if s in changed else [s]
        for s in names
    ]
    matched = sum(bool(m) for s, m in zip(names, matches) if s.startswith("_R"))
    return dict.fromkeys(chain(*matches)), matched


def outline_cold(obj, hot, binary):
    """Regenerate the Fat LTO object with repeated cold instructions shared.

    LLVM's outliner slows down code that runs often, and rustc can only turn it
    on for everything. Its saved bitcode lets us exclude the trained functions.
    """
    sysroot = subprocess.check_output(
        ["rustc", "--print", "sysroot"], text=True
    ).strip()
    tools = Path(sysroot, "lib/rustlib/x86_64-unknown-linux-gnu/bin")
    stem = obj.removesuffix(".o")
    Path(f"{stem}.hot.csv").write_text("".join(f"{s},nooutline\n" for s in hot))
    subprocess.run(
        [tools / "opt", "-passes=forceattrs", f"-forceattrs-csv-path={stem}.hot.csv"]
        + [f"{stem}.bc", "-o", f"{stem}.hot.bc"],
        check=True,
    )
    split = []
    clusters = None
    if binary in ("codex", "codex-exec-server"):
        if os.environ.get("SEN_V3_TRAIN_BLOCKS") == "1":
            split = ["-basic-block-address-map"]
        else:
            profile = HERE / f"{binary}-v3.blocks.gz"
            clusters = Path(f"{stem}.blocks")
            clusters.write_bytes(gzip.decompress(profile.read_bytes()))
            split = [
                f"-basic-block-sections={clusters}",
                "-bbsections-guided-section-prefix=false",
            ]
    subprocess.run(
        [
            tools / "llc",
            "-O2",
            "-filetype=obj",
            "-mcpu=x86-64-v3",
            "-relocation-model=pic",
        ]
        + ["-function-sections", "-data-sections", "-addrsig"]
        + [
            "-trap-unreachable",
            "-no-trap-after-noreturn",
            "-enable-machine-outliner=always",
        ]
        + split
        + [f"{stem}.hot.bc", "-o", f"{stem}.outlined.o"],
        check=True,
    )
    outlined = f"{stem}.outlined.o"
    if clusters is not None:
        # LLVM uses exact function names for block IDs, unlike the order list.
        names = {
            line[1:]
            for line in clusters.read_text().splitlines()
            if line.startswith("!_R")
        }
        matched = len(names & defined_symbols(outlined))
        print(
            f"{binary} blocks: matched {matched}/{len(names)} functions",
            file=sys.stderr,
        )
        if not matched:
            raise ValueError(
                f"No matching block-profile functions for {binary}; refresh {profile}"
            )
    return outlined


def order_constants(obj, order, script):
    """Keep jump tables and constants used by trained code on adjacent pages."""
    hot = {f".text.{name}" for name in order}
    sections = set()
    with subprocess.Popen(
        ["objdump", "-r", obj],
        stdout=subprocess.PIPE,
        text=True,
        env={**os.environ, "LC_ALL": "C"},
    ) as dump:
        selected = False
        for line in dump.stdout:
            if line.startswith("RELOCATION RECORDS FOR ["):
                selected = line.partition("[")[2].rstrip("]:\n") in hot
            elif selected and ".rodata." in line:
                if match := re.search(r" (\.rodata\.(?:\.Lanon\.|_R)[.\w]+)", line):
                    sections.add(match[1])
        if dump.wait():
            raise RuntimeError(f"Could not read relocations from {obj}")
    if not sections:
        print(
            f"No hot constants found in {obj}; keeping function order only",
            file=sys.stderr,
        )
        return []
    script.write_text(
        "SECTIONS { .rodata.hot : { *("
        + "\n".join(sorted(sections))
        + ") } } INSERT BEFORE .rodata;\n"
    )
    return ["-Xlinker", "-T", "-Xlinker", str(script)]


def defined_symbols(obj):
    return set(
        subprocess.check_output(
            ["nm", "--defined-only", "--format=just-symbols", obj], text=True
        ).split()
    )


def main():
    binary = os.environ["CARGO_BIN_NAME"]
    args = sys.argv[1:]
    # Release builds abort on panic, so nothing unwinds. Only backtraces used
    # these tables; panic messages keep their file and line.
    extra = ["-Xlinker", "-T", "-Xlinker", str(HERE / "discard-unwind-v3.lds")]
    profile = HERE / f"{binary}-v3.order.gz"
    if profile.exists():
        [obj] = [arg for arg in args if arg.endswith(".rcgu.o")]
        defined = defined_symbols(obj)
        names = gzip.decompress(profile.read_bytes()).decode().split()
        fragments = [name for name in names if name.endswith(".cold")]
        functions = [name for name in names if not name.endswith(".cold")]
        order, matched = bind(functions, defined)
        index = args.index(obj)
        if binary != "codex-app-server":
            hot = [name for name in order if name in defined][:PROTECTED]
            args[index] = outline_cold(obj, hot, binary)
        if fragments:
            # Demangling drops .cold. Never bind a fragment to its parent.
            cold = {s for s in defined_symbols(args[index]) if s.endswith(".cold")}
            placed, count = bind(fragments, cold)
            order.update(placed)
            matched += count
        print(
            f"{binary} layout: matched {matched}/{sum(s.startswith('_R') for s in names)} Rust names, {len(order)} symbols",
            file=sys.stderr,
        )
        path = Path(os.environ["CARGO_TARGET_DIR"]) / f"{binary}-v3.order"
        path.write_text("\n".join(order) + "\n")
        extra += ["-Xlinker", f"--symbol-ordering-file={path}"]
        if binary != "codex-code-mode-host":
            extra += order_constants(args[index], order, path.with_suffix(".lds"))
    linker = os.environ["CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER"]
    os.execv(linker, [linker, *args, *extra])


if __name__ == "__main__":
    main()
