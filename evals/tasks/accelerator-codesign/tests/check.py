import random
import time

from solution import schedule
from spec import cycles

r = random.Random(597)
shapes = [(i, i, i) for i in [3, 32, 64, 256, 512]] + [(4, 211, 219), (191, 199, 7)]
shapes.extend(tuple(r.randint(1, 512) for _ in range(3)) for _ in range(32))
total = base = 0
for shape in shapes:
    start = time.monotonic()
    plan = schedule(*shape)
    assert time.monotonic() - start < 0.25
    total += cycles(*shape, plan)
    base += cycles(*shape, (8, 2, 8, 8, 8, 1))
print(total, base)
assert total * 3 <= base
