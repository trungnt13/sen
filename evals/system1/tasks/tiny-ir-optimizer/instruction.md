Use Python 3.14 standard library only. Change only /app/solution.py.

Optimize straight-line integer IR. Return a list of `(op, dst, a, b)` tuples
accepted by `execute`, preserving every emitted value in order for arbitrary
integer inputs `x` and `y`. Operands are register names or integer literals.
Instructions are `add`, `sub`, `mul`, or `('emit', None, value, 0)`. Reads are
always defined and any register, including an input, may be overwritten. You
may introduce fresh register names. Do not mutate the input or use `eval` or
new opcodes.

Target at least 60% fewer executed instructions across varied programs with
reassignments, dead stores, constant chains and identities interspersed with
live work.
