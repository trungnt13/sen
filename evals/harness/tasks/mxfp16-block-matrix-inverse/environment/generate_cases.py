"""Generate the matrix fixtures with pinned NumPy."""

import argparse
from pathlib import Path

import numpy as np


parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("output", type=Path)
parser.add_argument("seed", type=int)
parser.add_argument("exponents", type=int, nargs=3)
args = parser.parse_args()
rng = np.random.default_rng(args.seed)

for n, exponent in zip((256, 512, 1024), args.exponents, strict=True):
    # Dense jitter and a permuted cycle keep diagonal and sparse approximations
    # from passing without making the inversion ill-conditioned.
    matrix = rng.uniform(-0.45 / n, 0.45 / n, (n, n))
    order = rng.permutation(n)
    matrix[order, np.roll(order, 1)] += rng.uniform(-0.3, 0.3, n)
    np.fill_diagonal(matrix, rng.uniform(0.95, 1.55, n) * rng.choice([-1, 1], n))
    matrix = np.ldexp(matrix, exponent).astype("<f4")
    path = args.output / str(n)
    path.mkdir(parents=True, exist_ok=True)
    matrix.tofile(path / "input.bin")
