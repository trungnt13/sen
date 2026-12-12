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
        elif isinstance(a, int) and isinstance(b, int):
            known[d] = {"add": a + b, "mul": a * b, "sub": a - b}[op]
        elif a == d and (b == 0 and op in ("add", "sub") or b == 1 and op == "mul"):
            continue
        else:
            known.pop(d, None)
            out.append((op, d, a, b))
    used = set()
    live = []
    for row in reversed(out):
        op, d, a, b = row
        if op == "emit" or d in used:
            used.discard(d)
            used.update(v for v in (a, b) if isinstance(v, str))
            live.append(row)
    return live[::-1]
