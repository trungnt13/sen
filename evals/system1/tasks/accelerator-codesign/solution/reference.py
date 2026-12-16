from spec import cycles


def schedule(m, k, n):
    plans = (
        (lanes, banks, a, b, c, db)
        for lanes, banks in [(32, 2), (16, 4), (8, 8)]
        for a in {min(m, x) for x in (4, 8, 16, 32, 64)}
        for b in {min(n, x) for x in (4, 8, 16, 32, 64)}
        for c in {min(k, x) for x in (2, 4, 8, 16, 32)}
        for db in (1, 2)
        if a * b + db * (a + b) * c <= 512 * banks
    )
    return min(plans, key=lambda p: cycles(m, k, n, p))


def schedule_batch(shapes):
    from itertools import product

    size = len(shapes)
    tiles = (1, 2, 4, 8, 12, 16, 24, 32, 48, 64)
    best = None
    winner = float("inf")
    for lanes, banks in [(32, 2), (16, 4), (8, 8)]:
        plans = []
        for a, b, c, d in product(tiles, tiles, (1, 2, 4, 8, 16, 32), (1, 2)):
            if a * b + d * (a + b) * c > 512 * banks:
                continue
            p = lanes, banks, a, b, c, d
            v = tuple(cycles(*s, p) for s in shapes)
            plans.append((sum(v), v, p))
        # A componentwise cheaper plan can always replace a dominated one.
        # Sorting by total means the cheaper plan must already be present.
        costs = []
        for _, v, p in sorted(plans):
            if not any(all(x <= y for x, y in zip(u, v)) for u, _ in costs):
                costs.append((v, p))

        # Select an incumbent greedily before exact search.
        incumbent = [float("inf")] * size
        for slot in range(min(5, len(costs))):
            i = min(
                range(slot, len(costs)),
                key=lambda i, costs=costs, incumbent=incumbent: sum(
                    map(min, costs[i][0], incumbent)
                ),
            )
            costs[slot], costs[i] = costs[i], costs[slot]
            incumbent = list(map(min, costs[slot][0], incumbent))
        # Per-shape minima over all remaining candidates relax the slot
        # limit. If this lower bound loses, no later choice can win.
        bound = [(float("inf"),) * size]
        for v, _ in reversed(costs):
            bound.append(tuple(map(min, v, bound[-1])))
        bound.reverse()
        if sum(bound[0]) >= winner:
            continue

        def search(first, remaining, scores, used, costs=costs, bound=bound):
            nonlocal winner, best
            for i in range(first, len(costs)):
                if sum(map(min, scores, bound[i])) >= winner:
                    break
                v, p = costs[i]
                new = tuple(map(min, v, scores))
                if new == scores:
                    continue
                total = sum(new)
                if total < winner:
                    winner = total
                    best = used + [p]
                if remaining > 1:
                    search(i + 1, remaining - 1, new, used + [p])

        search(0, 5, (float("inf"),) * size, [])
    return [min(best, key=lambda p: cycles(*s, p)) for s in shapes]
