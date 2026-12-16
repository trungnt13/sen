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


def check_batch(shapes, optimum):
    from solution import schedule_batch

    start = time.monotonic()
    plans = [tuple(p) for p in schedule_batch(shapes.copy())]
    assert time.monotonic() - start < 2
    assert len({p[:2] for p in plans}) == 1
    assert len(set(plans)) <= 5
    for _, _, a, b, c, _ in plans:
        assert {a, b} <= {1, 2, 4, 8, 12, 16, 24, 32, 48, 64}
        assert c in (1, 2, 4, 8, 16, 32)
    value = sum(cycles(*s, p) for s, p in zip(shapes, plans, strict=True))
    print("batch", value, optimum)
    assert value == optimum


# Optimal totals for the fixed cycle model, not a prescribed assignment.
check_batch([dense[0]], 1668)
check_batch([thin[1], thin[1], thin[5]], 36850)
check_batch(dense[4:8] + shallow[4:7] + thin[5:8], 2161704)
check_batch(thin[2:7] + [(n, k, m) for m, k, n in thin[2:7]], 239718)
check_batch(dense[-10:], 3608020)

# Larger batches make partitioning all subsets of the shapes impractical.
r = random.Random(8971)
for limits, optimum in [
    ((512, 512, 512), 15783474),
    ((512, 16, 512), 2578274),
    ((16, 512, 512), 1124370),
    ((14, 512, 14), 65383),
]:
    check_batch([tuple(r.randint(1, x) for x in limits) for _ in range(40)], optimum)
