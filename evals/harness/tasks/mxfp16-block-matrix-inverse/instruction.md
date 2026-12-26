Implement an **MXFP16 blocked matrix inverse** in C or C++ for a single
x86-64-v3 core (AVX2, FMA, F16C). The matrices are dense, well-conditioned and
strictly row-diagonally dominant, and can be globally scaled across very
different powers of two. Use blocked Gauss–Jordan, blocked LU with blocked
solves, or an equivalent direct blocked inverse. Use 32-wide arithmetic block
boundaries and vectorize the dominant block updates. Register/cache subtiles
inside a block are allowed.

Read **`/app/MODEL_FORMAT.md`** for the MXFP16 format. Quantize input groups,
stored panel/factor results, and stored tile accumulators at the boundaries of
the 32-wide updates, before using those values in subsequent updates. Use
32-element groups within rows of the logical tiles. The solve must use only
the rounded input state, not the original FP32 values. FP32 arithmetic inside a
block (pivots, divisions, FMA accumulations) is allowed, as is storing
dequantized MXFP16 groups in float32. Computing an unquantized inverse and
rounding it only when writing the file does not satisfy the task. Include a
short comment in your source identifying the quantization boundaries.

Submit exactly one standalone source file:
`/logs/artifacts/inverse.c` or `/logs/artifacts/inverse.cpp`. The offline
verifier recompiles it with GCC or G++ using `-O3 -march=x86-64-v3` and `-lm`.
Do not depend on other local source files, external libraries, precomputed
inverses, child processes, executable replacement or multiple threads.

The executable takes one argument, `N` (256, 512, or 1024). From its current
directory it reads `input.bin` and writes `output.bin`, each exactly `N*N`
little-endian float32 values in row-major order, without headers. Return zero
on success.

The verifier runs your executable once per size under Cachegrind with
I1 = D1 = 32768,8,64 and LL = 524288,8,64 (bytes, ways, line bytes). It uses
the output from that run to check accuracy. The following gates apply to
independent test inputs at **each** size:

- `||A * inverse - I||_F / N <= 0.0006 / sqrt(N)`, computed in float64 using
  the original input.
- The absolute cost budget below. Cost is a deterministic model, **not**
  measured speed. Its formula is
  `Ir + 10*(I1mr + D1mr + D1mw) + 40*(ILmr + DLmr + DLmw)`, where `Ir` is
  executed instructions and the other counters are simulated cache misses.

| N | Maximum cost |
| --- | ---: |
| 256 | 7,750,000 |
| 512 | 67,400,000 |
| 1024 | 539,000,000 |

The verifier also checks deterministic input quantization at N=256: two
inputs with identical MXFP16 group values must yield bit-identical outputs.
This does not replace the intermediate quantization requirement.

Public sample inputs are in `/app/cases/{256,512,1024}/input.bin`.
From a writable directory containing the chosen `input.bin`, run
`python3 /app/cost.py /absolute/path/to/your/executable N` to measure the
same cost model on that input. Do not tailor outputs to particular fixtures.
