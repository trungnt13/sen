import random
from math import factorial
from operator import add, mul, sub

from solution import compile_fixed, optimize

OPS = {"add": add, "sub": sub, "mul": mul}


def execute(code, inputs, modulus=None):
    regs = inputs.copy()
    trace = []
    for row in code:
        assert type(row) is tuple
        op, dst, a, b = row
        assert type(a) in (str, int) and type(b) in (str, int)
        x = regs[a] if isinstance(a, str) else a
        if op == "emit":
            assert dst is None and b == 0
            trace.append(x if modulus is None else x % modulus)
        else:
            assert type(dst) is str
            y = regs[b] if isinstance(b, str) else b
            regs[dst] = OPS[op](x, y)
            if modulus:
                regs[dst] %= modulus
    return trace


r = random.Random(83)
programs = [
    [
        ("add", "_0", 0, "x"),
        ("mul", "x", "y", 1),
        ("sub", "y", "_0", "x"),
        ("emit", None, "y", 0),
        ("sub", "y", "_0", "_0"),
        ("emit", None, "_0", 0),
        ("emit", None, "x", 0),
        ("emit", None, "y", 0),
    ],
    [
        ("mul", "t", -3, 5),
        ("emit", None, "t", 0),
        ("add", "u", "t", 7),
        ("mul", "t", "x", "y"),
        ("emit", None, "t", 0),
        ("emit", None, "u", 0),
    ],
]
for i in range(60):
    defined = ["x", "y"]
    names = defined + [f"t{i}_{j}" for j in range(r.randint(2, 8))]
    code = []
    for _ in range(r.randint(24, 72)):
        a, b = r.choices(defined + [r.randrange(-8, 9)], k=2)
        kind = r.randrange(8)
        if kind < 2:
            code.append(("emit", None, a, 0))
            continue
        op = r.choice(tuple(OPS))
        dst = r.choice(names)
        if kind == 2:
            a, b = r.randrange(-8, 9), r.randrange(-8, 9)
        elif kind == 3:
            b = 1 if op == "mul" else 0
            if op != "sub" and r.getrandbits(1):
                a, b = b, a
        code.append((op, dst, a, b))
        if dst not in defined:
            defined.append(dst)
    code.append(("emit", None, r.choice(defined), 0))
    programs.append(code)

total = after = 0
for code in programs:
    original = code.copy()
    out = optimize(code)
    assert code == original and type(out) is list
    total += len(code)
    after += len(out)
    for x, y in [(0, 0), (-11, 37), (r.getrandbits(72), -r.getrandbits(72))]:
        env = {"x": x, "y": y}
        assert execute(code, env) == execute(out, env)
print(after, total)
assert 100 * after <= 40 * total


def check_fixed(source, bits, fits):
    original = source.copy()
    out = compile_fixed(source, bits)
    assert source == original
    if not fits:
        assert out is None
        return
    assert type(out) is list
    blocks = []
    start = products = 0
    scratch = set()
    for pos, (op, d, a, b) in enumerate(out):
        if op == "emit":
            assert pos - start < 12 and products <= 1
            blocks.append(out[start : pos + 1])
            start, products = pos + 1, 0
        else:
            scratch.add(d)
            products += op == "mul" and isinstance(a, str) and isinstance(b, str)
    assert (
        start == len(out) and len(scratch) <= 3 and not scratch.intersection({"x", "y"})
    )
    modulus = 1 << bits
    for _ in range(8):
        env = {"x": r.randrange(modulus), "y": r.randrange(modulus)}
        assert execute(source, env, modulus) == [
            execute(block, env, modulus)[0] for block in blocks
        ]


# Expanded products share one affine factor. Scratch names and inputs
# are reused in the source, independently of target register allocation.
for bits in (8, 16, 32):
    modulus = 1 << bits
    code = [("add", "u", "x", 0), ("add", "v", "y", 0)]
    for _ in range(3):
        code.append(("mul", "sum", "u", 0))
        for dst in ("x", "y", "y", "y", "y"):
            code.extend(
                [
                    ("mul", dst, "u", r.randint(-9, 9)),
                    ("mul", "s", r.randint(-9, 9), "v"),
                    ("sub", dst, dst, "s"),
                    ("add", dst, r.randint(-20, 20), dst),
                ]
            )
            if dst == "y":
                code.extend(
                    [
                        ("mul", "r", "x", "y"),
                        (r.choice(["add", "sub"]), "sum", "sum", "r"),
                    ]
                )
        code.extend([("mul", "sum", "sum", -5), ("emit", None, "sum", 0)])

    # Products of consecutive integers have exact common divisor n!.
    # Halving the scale exposes a mixed difference of order >2, which
    # cannot occur in any quadratic, even though it vanishes on a small grid.
    for i, j in [(0, bits), (3, 2), (bits // 2, bits // 2)]:
        suffix = [("add", "p", 1, 0)]
        for src, degree in [("u", i), ("v", j)]:
            for k in range(degree):
                suffix.extend([("sub", "q", src, k), ("mul", "p", "p", "q")])
        factor = factorial(i) * factorial(j)
        scale = modulus // (factor & -factor)
        for fits in (False, True):
            source = (
                code
                + suffix
                + [
                    ("mul", "p", "p", scale if fits else scale // 2),
                    ("add", "p", "sum", "p"),
                    ("emit", None, "p", 0),
                ]
            )
            check_fixed(source, bits, fits)

    # x²+y² cannot split modulo 4. With enough scaling only a
    # modulo-2 factorization is needed, with linear correction.
    squares = [("mul", "a", "x", "x"), ("mul", "b", "y", "y")]
    for scale, fits in [(1, False), (modulus // 8, False), (modulus // 4, True)]:
        check_fixed(
            squares
            + [
                ("add", "a", "a", "b"),
                ("mul", "a", "a", scale),
                ("emit", None, "a", 0),
            ],
            bits,
            fits,
        )
    for c in (0, 1, 7, modulus // 2 - 1):
        check_fixed(
            squares
            + [
                ("mul", "a", "a", -(c * c)),
                ("add", "a", "a", "b"),
                ("emit", None, "a", 0),
            ],
            bits,
            True,
        )
    square = [("mul", "x", "x", 2)] + [("mul", "x", "x", "x")] * 32
    check_fixed(square + [("emit", None, "x", 0)], bits, True)
