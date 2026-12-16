def schedule(m, k, n):
    return 8, 2, 8, 8, 8, 1


def schedule_batch(shapes):
    return [schedule(*shape) for shape in shapes]
