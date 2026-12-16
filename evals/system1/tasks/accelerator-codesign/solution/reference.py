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
