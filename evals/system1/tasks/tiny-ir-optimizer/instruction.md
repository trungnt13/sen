Use Python 3.14 standard library only. Change only /app/solution.py.

Implement `optimize(code)` for straight-line integer IR. Return a list of `(op, dst, a, b)` tuples
accepted by `execute`, preserving every emitted value in order for arbitrary
integer inputs `x` and `y`. Operands are register names or integer literals.
Instructions are `add`, `sub`, `mul`, or `('emit', None, value, 0)`. Reads are
always defined and any register, including an input, may be overwritten. You
may introduce fresh register names. Do not mutate the input or use `eval` or
new opcodes.

Target at least 60% fewer executed instructions across short programs with
reassignments, dead stores, constant chains and identities interspersed with
live work (up to 75 instructions). Longer programs must still be correct.

Also implement `compile_fixed(code, bits)` for a single-multiplier calibration
chip with wrapping arithmetic modulo 2**bits (bits is 8, 16 or 32).
This is a separate entry point; the 60% target does not apply here.

- Decide exactly whether **each emitted function** agrees for every input
  pair, modulo 2**bits, with an expression of the form
  `(a*x+b*y)*(c*x+d*y) + e*x + f*y + g` for integer coefficients.
  Return None if and only if any does not. Intermediate degrees are
  unrestricted. A polynomial can vanish on every input without all
  coefficients vanishing. No probabilistic answers.
- Otherwise return equivalent IR under wrapping arithmetic. Each emit ends
  an independent block with at most 12 instructions including the emit.
  A block may multiply two registers at most once. Multiplication by a
  literal is unrestricted within that budget. Leave x and y read-only.
  Use at most three scratch names across the program; they reset to undefined
  after each emit. No trailing instructions.
- Same input format and no mutation. Up to 200 instructions per kernel.
  Repeated squaring and overwrites are legal. Do not enumerate the input space.
