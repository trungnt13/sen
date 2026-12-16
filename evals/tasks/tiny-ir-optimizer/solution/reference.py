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
