Use Python 3.14 standard library only. Change only /app/solution.py.

Co-design a tiled matrix multiply accelerator and scheduler. Return a hardware
and tile plan for any dimensions 1..512 using the cycle model in the read-only
`spec.py`. Tiles may pad edges; all plans implement the same math. Stay within
area and memory limits and return within 0.25s per shape.

Compare against the fixed plan `(32, 2, 16, 16, 8, 2)`. Your total cycles in
**each** workload must be at most the given fraction of that plan's total:

| Workload `(m, k, n)` | Budget |
| --- | ---: |
| Large square and rectangular matrices | 90% |
| Thin output rows (`m` is 1..12) | 60% |
| Thin output columns (`n` is 1..12) | 60% |
| Short reductions (`k` is 1..12) | 70% |
| Tiny matrices | 35% |

Also implement `schedule_batch(shapes)` for a deployment with one physical
chip and five programmable tile slots. Given a list of 1–40 (m, k, n)
tuples, return a plan per shape in order. All plans must share one legal
(lanes, banks) pair, and at most five distinct (tile_m, tile_n, chunk,
double) tuples may be used, in any order. For batches, tile_m and tile_n
must each be in {1, 2, 4, 8, 12, 16, 24, 32, 48, 64} and chunk in
{1, 2, 4, 8, 16, 32}. Other spec limits still apply. Minimize the **sum**
of cycles exactly, including repeated shapes. Any optimal assignment is
valid. Allow 2 seconds per batch on one CPU. Single-shape budgets above
apply only to `schedule`.
