#!/usr/bin/env python3
"""Bind a pinned function order to the current Fat LTO object, then link."""

import gzip
import os
import subprocess
import sys
from pathlib import Path


def demangle(symbols):
    # Rust v0 backreferences use byte offsets. Removing a crate hash in
    # the mangled name would leave those offsets dependent on its width.
    result = subprocess.run(
        ["c++filt", "-i", "-s", "rust"],
        input="\n".join(symbols) + "\n",
        capture_output=True,
        text=True,
        check=True,
    )
    return dict(zip(symbols, result.stdout.splitlines(), strict=True))


with gzip.open(Path(__file__).with_name("code-mode-v3.order.gz"), "rt") as profile:
    names = profile.read().splitlines()
objects = [arg for arg in sys.argv[1:] if arg.endswith(".rcgu.o")]
if len(objects) != 1:
    raise SystemExit("Expected one Fat LTO object for the v3 Code Mode host")
symbols = subprocess.check_output(
    ["nm", "--defined-only", "--format=just-symbols", *objects], text=True
)
rust = {s for s in symbols.splitlines() if s.startswith("_R")}
missing = [s for s in names if s.startswith("_R") and s not in rust]
# Keep exact matches and use only unambiguous readable names as fallback.
unique = {}
for symbol, key in demangle(sorted(rust)).items():
    unique[key] = symbol if key not in unique else None
fallback = demangle(missing) if missing else {}
order = dict.fromkeys(unique.get(fallback[s]) if s in fallback else s for s in names)
order.pop(None, None)
print(f"Code Mode layout: {len(order)}/{len(names)} symbols selected", file=sys.stderr)
path = Path(os.environ["CARGO_TARGET_DIR"]) / "code-mode-v3.order"
path.write_text("\n".join(order) + "\n")
linker = os.environ["CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER"]
os.execv(linker, [linker, *sys.argv[1:], "-Xlinker", f"--symbol-ordering-file={path}"])
