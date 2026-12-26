"""Merge the counters of each workload so that it gets its intended share of the profile."""

import argparse
import json
import re
import subprocess
from math import gcd
from pathlib import Path

# Percent of all counts. Raw totals say how much a script repeats, not how much it matters.
SHARES = {"long": 31, "team": 30, "multi": 19, "store": 9, "fallback": 7, "exec": 4}
# One function above this share means that a script repeats itself, not that users wait for it.
LARGEST_FUNCTION = 0.08


def show(profdata, path, *options):
    return subprocess.run(
        [profdata, "show", *options, path], check=True, capture_output=True, text=True
    ).stdout


def functions(profdata, path):
    """Return the summed counters of every function."""
    totals, name = {}, None
    for line in show(profdata, path, "--all-functions", "--counts").splitlines():
        if match := re.match(r"  (\S.*):$", line):
            name = match[1]
        elif "Block counts: [" in line:
            totals[name] = totals.get(name, 0) + sum(
                map(int, re.findall(r"\d+", line.split("[", 1)[1]))
            )
    return totals


def choose(totals):
    """Smallest whole weights that put every workload within 3% of its share."""
    unit = max(totals[case] / share for case, share in SHARES.items())
    for scale in range(1, 1000):
        weights = {
            case: max(1, round(scale * unit * share / totals[case]))
            for case, share in SHARES.items()
        }
        mass = sum(weights[case] * totals[case] for case in SHARES)
        if all(
            abs(weights[case] * totals[case] * 100 / mass / share - 1) < 0.03
            for case, share in SHARES.items()
        ):
            divisor = gcd(*weights.values())
            return {case: weight // divisor for case, weight in weights.items()}
    raise SystemExit("No small whole weights reach the intended shares")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--profdata",
        required=True,
        help="llvm-profdata of the Rust toolchain that built the CLI",
    )
    parser.add_argument(
        "profiles", type=Path, help="Directory written by run.py --profiles"
    )
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    raw, totals = {}, {}
    for case in SHARES:
        files = list((args.profiles / case).glob("*.profraw"))
        if len(files) != 1:
            raise SystemExit(f"Expected one CLI profile for {case}, found {len(files)}")
        raw[case] = files[0]
        totals[case] = sum(functions(args.profdata, files[0]).values())
    weights = choose(totals)
    subprocess.run(
        [
            args.profdata,
            "merge",
            "--failure-mode=any",
            "-o",
            args.output,
            *(f"--weighted-input={weights[case]},{raw[case]}" for case in SHARES),
        ],
        check=True,
    )
    merged = functions(args.profdata, args.output)
    mass = sum(merged.values())
    top = sorted(merged.items(), key=lambda item: -item[1])[:12]
    print(
        json.dumps(
            {
                "counts": totals,
                "weights": weights,
                "total": mass,
                "top": [[round(100 * count / mass, 2), name] for name, count in top],
            },
            indent=1,
        )
    )
    if top[0][1] > LARGEST_FUNCTION * mass:
        raise SystemExit(
            f"{top[0][0]} alone has {100 * top[0][1] / mass:.0f}% of all counts. Fix the workload that repeats it."
        )


if __name__ == "__main__":
    main()
