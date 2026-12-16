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
