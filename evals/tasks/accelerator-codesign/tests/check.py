import random
import time

from solution import schedule
from spec import cycles

r = random.Random(597)
dense = [(i, i, i) for i in (31, 64, 255, 512)]
dense.extend(tuple(r.randint(64, 512) for _ in range(3)) for _ in range(24))
thin = [(4, 211, 219)] + [
    (m, r.randint(64, 512), r.randint(64, 512)) for m in range(1, 13)
]
shallow = [(191, 7, 199)] + [
    (r.randint(64, 512), k, r.randint(64, 512)) for k in range(1, 13)
]
workloads = [
    ("dense", dense, 90),
    ("thin rows", thin, 60),
    ("thin columns", [(n, k, m) for m, k, n in thin], 60),
    ("short reductions", shallow, 70),
    ("tiny", [(1, 1, 1), (3, 3, 3), (2, 9, 13), (17, 5, 4)], 35),
]
for name, shapes, budget in workloads:
    total = base = 0
    for shape in shapes:
        start = time.monotonic()
        plan = tuple(schedule(*shape))
        assert time.monotonic() - start < 0.25, shape
        total += cycles(*shape, plan)
        base += cycles(*shape, (32, 2, 16, 16, 8, 2))
    print(name, total, base)
    assert 100 * total <= budget * base, name
