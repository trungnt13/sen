from math import ceil


def cycles(m, k, n, plan):
    lanes, banks, tile_m, tile_n, chunk, double = plan
    if not (
        lanes in (4, 8, 16, 32) and banks in (1, 2, 4, 8) and lanes + 4 * banks <= 40
    ):
        raise ValueError("area")
    if any(type(x) is not int or x <= 0 for x in plan) or double not in (1, 2):
        raise ValueError("hardware")
    a, b, c = tile_m, tile_n, chunk
    if a * b + double * (a + b) * c > 512 * banks:
        raise ValueError("scratchpad")
    mac = ceil(a * b / lanes) * c
    dma = ceil((a + b) * c / (2 * banks)) + 12
    inner = ceil(k / c)
    one = mac + dma + (inner - 1) * (max(mac, dma) if double == 2 else mac + dma)
    return ceil(m / a) * ceil(n / b) * (one + ceil(a * b / banks) + 6)
