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
    return code.copy()


def compile_fixed(code, bits):
    return None
