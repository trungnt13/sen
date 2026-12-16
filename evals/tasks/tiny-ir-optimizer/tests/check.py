import random
from operator import add, mul, sub

from solution import optimize

OPS = {"add": add, "sub": sub, "mul": mul}


def execute(code, inputs):
    regs = inputs.copy()
    trace = []
    for row in code:
        assert type(row) is tuple
        op, dst, a, b = row
        assert type(a) in (str, int) and type(b) in (str, int)
        x = regs[a] if isinstance(a, str) else a
        if op == "emit":
            assert dst is None and b == 0
            trace.append(x)
        else:
            assert type(dst) is str
            y = regs[b] if isinstance(b, str) else b
            regs[dst] = OPS[op](x, y)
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
