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


def optimize(code):
    known = {}
    out = []
    for op, d, a, b in code:
        a, b = known.get(a, a), known.get(b, b)
        if op == "emit":
            out.append((op, d, a, 0))
            continue
        if isinstance(a, int) and isinstance(b, int):
            value = {"add": a + b, "mul": a * b, "sub": a - b}[op]
        elif (op, a) in (("add", 0), ("mul", 1)):
            value = b
        elif (op, b) in (("add", 0), ("sub", 0), ("mul", 1)):
            value = a
        elif (op == "mul" and 0 in (a, b)) or (op == "sub" and a == b):
            value = 0
        else:
            # Keep aliases valid even when their source register is overwritten.
            value = f"_{len(out)}"
            out.append((op, value, a, b))
        known[d] = value
    used = set()
    live = []
    for row in reversed(out):
        op, d, a, b = row
        if op == "emit" or d in used:
            used.discard(d)
            used.update(v for v in (a, b) if isinstance(v, str))
            live.append(row)
    return live[::-1]


def compile_fixed(code, bits):
    mod = 1 << bits

    def trace(x, y):
        regs = {"x": x, "y": y}
        result = []
        for op, d, a, b in code:
            a, b = regs.get(a, a), regs.get(b, b)
            if op == "emit":
                result.append(a % mod)
            else:
                regs[d] = {"add": a + b, "sub": a - b, "mul": a * b}[op] % mod
        return result

    # Six points determine a candidate as a function. Second differences
    # are even. Dividing by 2 is safe before reducing the linear terms.
    polys = []
    for f, u, v, w, t, z in zip(
        trace(0, 0),
        trace(1, 0),
        trace(0, 1),
        trace(2, 0),
        trace(0, 2),
        trace(1, 1),
        strict=True,
    ):
        a = (w - 2 * u + f) // 2
        c = (t - 2 * v + f) // 2
        polys.append((a, z - u - v + f, c, u - f - a, v - f - c, f))
    # Integer polynomials have integer coefficients in the falling-factorial
    # basis. Terms of order >= n in either variable vanish modulo mod once
    # n! is a multiple of mod. Newton differences on the grid decide equality.
    n = 1
    factorial = 1
    while factorial % mod:
        n += 1
        factorial *= n
    for x in range(n):
        for y in range(n):
            if trace(x, y) != [
                ((a * x + b * y + d) * x + (c * y + e) * y + f) % mod
                for a, b, c, d, e, f in polys
            ]:
                return None
    out = []
    for a, b, c, d, e, f in polys:
        # The square coefficients are determined only modulo mod/2:
        # x²-x and y²-y are always even. Transfer common factors of two
        # between factors until one has a unit, then normalize it to 1.
        for x, y, A, C, D, E in (("x", "y", a, c, d, e), ("y", "x", c, a, e, d)):
            # (x+s*y)(A*x+t*y), with t=b-A*s, gives the required xy term.
            s = root(A, -b, C, mod // 2)
            if s is not None:
                break
        else:
            return None
        t = b - A * s
        out.extend(
            [
                ("mul", "r", y, s),
                ("add", "r", "r", x),
                ("mul", "u", x, A),
                ("mul", "v", y, t),
                ("add", "u", "u", "v"),
                ("mul", "r", "r", "u"),
                ("mul", "u", x, D),
                ("mul", "v", y, E + C - s * t),
                ("add", "r", "r", "u"),
                ("add", "r", "r", "v"),
                ("add", "r", "r", f),
                ("emit", None, "r", 0),
            ]
        )
    return out


def root(a, b, c, mod):
    """Solve a*z²+b*z+c = 0 modulo a power of two by lifting one bit."""
    if mod == 1:
        return 0
    if not (a | b | c) & 1:
        return root(a // 2, b // 2, c // 2, mod // 2)
    for bit in (0, 1):
        value = (a + b) * bit + c
        if not value % 2:
            high = root(2 * a, 2 * a * bit + b, value // 2, mod // 2)
            if high is not None:
                return 2 * high + bit
    return None
