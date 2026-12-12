import random

from solution import optimize


def execute(code, inputs):
    regs = inputs.copy()
    trace = []
    for op, dst, a, b in code:
        x = regs[a] if isinstance(a, str) else a
        y = regs[b] if isinstance(b, str) else b
        if op == "emit":
            trace.append(x)
        else:
            regs[dst] = {"add": x + y, "sub": x - y, "mul": x * y}[op]
    return trace


r = random.Random(83)
total = after = 0
for i in range(60):
    code = []
    for j in range(8):
        d = r.choice(["x", "y"])
        code.extend(
            [
                ("mul", "c", r.randrange(-4, 5), 2),
                ("add", "c", "c", j),
                ("add", d, d, "c"),
                ("mul", d, d, 1),
                ("sub", "z", "y", "x"),
                ("emit", None, d, 0),
                ("add", "z", "x", "c"),
                ("sub", d, "z", d),
                ("emit", None, d, 0),
            ]
        )
    out = optimize(code.copy())
    assert type(out) == list
    total += len(code)
    after += len(out)
    for x, y in [(0, 0), (-11, 37), (i, 17), (-1000, i)]:
        env = {"x": x, "y": y}
        assert execute(code, env) == execute(out, env)
print(after, total)
assert after <= total * 0.55
