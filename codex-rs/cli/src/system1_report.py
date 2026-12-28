import argparse, bisect, datetime, itertools, json, pathlib, re, stat, sys, time, uuid
from collections import Counter, defaultdict
p = argparse.ArgumentParser(prog="sen system1")
root = pathlib.Path(sys.argv.pop(1)) / "system1"
p.add_argument("command", choices=["report"])
p.add_argument("--since", default="7d", help="e.g. 30m, 24h or 7d")
p.add_argument("--thread", type=uuid.UUID)
p.add_argument("--group-by", choices=["model", "backend"])
a = p.parse_args()
if not re.fullmatch("[1-9][0-9]{0,10}[smhdw]", a.since): p.error("expected a positive duration such as 7d")
cut = max(0, time.time() - int(a.since[:-1]) * dict(s=1, m=60, h=3600, d=86400, w=604800)[a.since[-1]])
since = datetime.datetime.fromtimestamp(cut, datetime.timezone.utc)
print(f"System1 report since {since}" + (f" for thread {a.thread}" if a.thread else ""))
groups = defaultdict(lambda: (Counter(), Counter(), Counter(), Counter()))
lost = bad = errors = 0
fields = "at_ms step trigger outcome elapsed_ms baseline previous selected effective http_attempted fallback".split()
for path in sorted(root.glob("v1-????-??-??.jsonl")) if not root.is_symlink() else []:
    if path.name[3:13] < since.date().isoformat() or not re.fullmatch(r"v1-\d{4}-\d\d-\d\d\.jsonl", path.name): continue
    try:
        info = path.lstat()
        if not stat.S_ISREG(info.st_mode) or info.st_size > 32 << 20: raise OSError
        with path.open("rb") as f:
            for line in f:
                try:
                    if len(line) > 1 << 20 or not line.endswith(b"\n"): raise ValueError
                    tid, turn, model, backend, budget, drops, rows = json.loads(line)
                    if a.thread and str(a.thread) != tid: continue
                    steps = [r for r in rows if r[0] >= cut * 1000]
                    if type(drops) != int or any(len(r) != 11 or type(r[3]) != str or type(r[4]) != int or
                            type(r[8]) not in (str, type(None)) or not all(type(v) is bool for v in r[9:]) for r in steps): raise ValueError
                    lost += drops
                except (ValueError, TypeError, IndexError, KeyError, RecursionError):
                    bad += 1
                    continue
                if not steps: continue
                group = {None: "Overall", "model": f"Model {model!r}", "backend": f"Backend {backend!r}"}[a.group_by]
                totals, reasons, efforts, latency = groups[group]
                totals["batches"] += 1
                if a.thread: print(f"Turn {turn!r} model={model!r} backend={backend!r} budget_ms={budget!r}")
                for row in steps:
                    at, n, trigger, why, ms, base, prev, selected, effort, http, fallback = row
                    totals.update(steps=n is not None, unsampled=n is None, http_attempts=http, fallbacks=fallback)
                    reasons[why] += 1
                    if n is not None: efforts[effort or "unspecified"] += 1
                    if http: latency[ms] += 1
                    if a.thread: print(" ".join(f"{k}={v!r}" if k != "step" else f"step={n if type(n) is int else 'unsampled'}" for k, v in zip(fields, row)))
    except OSError: errors += 1
if not groups: print("No matching System1 records.")
for group, (totals, reasons, efforts, latency) in sorted(groups.items()):
    totals["decisions"] = sum(reasons[k] for k in ("changed", "selected", "unchanged"))
    for kind in ("skip", "timeout", "error"): totals[kind+"s"] = sum(n for k, n in reasons.items() if k.startswith(kind+"_"))
    print(group + ": " + " ".join(f"{k}={v}" for k, v in totals.items()))
    if latency:
        c = list(itertools.accumulate(map(latency.get, times := sorted(latency))))
        print("HTTP-attempted latency (ms): p50={} p95={} p99={} max={}".format(*(times[bisect.bisect_left(c, c[-1]*q/100)] for q in (50,95,99,100))))
    print(f"Effective effort: {dict(efforts)}\nOutcomes: {dict(reasons)}")
print(f"Scan gaps (scanned files): unattributed dropped records={lost}; malformed, oversized or incomplete lines={bad}; read errors={errors}")
