"""Write a self-contained summary. No prompts, provider responses or keys."""

import json
import random
from collections import Counter, defaultdict
from html import escape
from statistics import mean, median


def fmt(x, digits=0):
    return "—" if x is None else f"{x:.{digits}f}"


def validity(row):
    issues = []
    if row["status"] == "error":
        issues.append("error")
    meta = row["metadata"]
    if meta.get("rerouted"):
        issues.append("rerouted")
    if meta.get("measurement_error"):
        issues.append(meta["measurement_error"])
    if (s := meta.get("system1")) is not None and row["status"] != "timeout":
        if s.get("nonaccepted"):
            issues.append("degraded")
        if s["missing"] or not (s.get("efforts") or s.get("selected")):
            issues.append("incomplete")
    return ", ".join(issues)


def delta(pairs, metric, digits):
    # Resample tasks, not correlated attempts on the same task.
    by_task = defaultdict(list)
    for a, b in pairs:
        if a[metric] is None or b[metric] is None:
            return "—"
        by_task[a["task"]].append(b[metric] - a[metric])
    values = list(map(mean, by_task.values()))
    if not values:
        return "—"
    result = fmt(mean(values), digits)
    if len(values) >= 5:
        rng = random.Random(398)
        samples = sorted(mean(rng.choices(values, k=len(values))) for _ in range(2000))
        result += f" [{fmt(samples[49], digits)}, {fmt(samples[1949], digits)}]"
    return result


def selector_stats(records):
    attempts = [s for s in records if "efforts" in s]
    if not attempts:
        return ["No log"] + ["—"] * 7

    def distribution(counter):
        return ", ".join(f"{e}: {n}" for e, n in sorted(counter.items())) or "—"

    counts = Counter(e for s in attempts for e in s["efforts"])
    failures = Counter()
    for s in attempts:
        failures.update(s["failures"])
    ok = counts.total()
    total = ok + failures.total()

    def tally(key):
        return sum(s[key] for s in attempts)

    return [
        f"{ok}/{total} ({ok / total:.0%})" if total else "—",
        distribution(failures),
        distribution(Counter(e for s in attempts for e in s["selected"])),
        tally("missing"),
        f"{tally('requests')} + {tally('warmups')}",
        tally("elapsed_ms"),
        f"{tally('escalations')} / {tally('reversals')}",
        distribution(counts),
    ]


def compare(index, baseline, candidate):
    pairs = [
        (baseline[k], row)
        for k, row in candidate.items()
        if not row["issue"] and not baseline[k]["issue"]
    ]
    passed = [(a, b) for a, b in pairs if a["success"] and b["success"]]
    gains, losses = [], []
    for a, b in pairs:
        if a["success"] != b["success"]:
            changes = gains if b["success"] else losses
            changes.append(f"{b['task']} #{b['repeat']}")
    return [
        index,
        f"{len(pairs)}/{len(candidate)}",
        delta(pairs, "success", 1),
        ", ".join(gains) or "—",
        ", ".join(losses) or "—",
        len(passed),
        delta(passed, "seconds", 2),
        delta(passed, "reasoning", 1),
        delta(passed, "cost", 5),
    ]


def report(directory, rows):
    groups = defaultdict(dict)
    matched = set()
    invalid = set()
    for r in rows:
        key = r["task"], r["repeat"]
        groups[r["variant"]][key] = r
        r["issue"] = validity(r)
        r["success"] = 100 * (r["status"] == "pass")
        # Exec also emits zero when the provider omitted the counter.
        r["reasoning"] = (
            r["metadata"].get("usage", {}).get("reasoning_output_tokens") or None
        )
        matched.add(key)
        if r["issue"] or not r["success"]:
            invalid.add(key)
    matched -= invalid
    parts = [
        """<!doctype html><meta charset=utf-8><title>SEN evals</title>
<style>body{font:16px system-ui;margin:3em auto;max-width:1400px;color:#183346}
table{width:100%;border-collapse:collapse;font-variant-numeric:tabular-nums}
td,th{text-align:right;padding:.55em;border-bottom:1px solid #ddd}
td:first-child,th:first-child{text-align:left}.pass{color:#08744b}
.fail,.timeout,.error{color:#b12230}pre{white-space:pre-wrap;overflow-wrap:anywhere}
</style><h1>SEN evals</h1>""",
        f"<p>Run {directory.name} · {len(matched)} clean task/repeat passes shared by all variants.</p>",
    ]

    def table(columns, items):
        headers = columns.split("|") if isinstance(columns, str) else columns
        parts.append(
            "<table><tr>" + "".join(f"<th>{escape(h)}</th>" for h in headers) + "</tr>"
        )
        for fields in items:
            parts.append(
                "<tr>"
                + "".join(
                    f'<td class="{x if x in ("pass", "fail", "error", "timeout") else ""}">{escape(str(x))}</td>'
                    for x in fields
                )
                + "</tr>"
            )
        parts.append("</table>")

    summary = []
    comparisons = []
    selectors = []
    models = {}
    for i, group in sorted(groups.items()):
        config = json.loads(next(iter(group.values()))["settings"])
        opts = config["kwargs"]
        if config["model_name"]:
            models[i] = config["model_name"]
        label = [str(i), config["name"] or config["model_name"]]
        if opts.get("hashes"):
            label.append(opts["hashes"][0][:10])
        if opts.get("config"):
            label.append(opts["config"])
        title = escape(" · ".join(label))
        parts.append(
            f"<details><summary>{title}</summary><pre>{escape(json.dumps(config, indent=2))}</pre></details>"
        )
        wins = sum(r["status"] == "pass" for r in group.values())
        issues = sum(bool(r["issue"]) for r in group.values())
        costs = [r["cost"] for r in group.values()]
        total = None if issues or None in costs else sum(costs)
        times = [group[k]["seconds"] for k in matched]
        tokens = [group[k]["reasoning"] for k in matched]
        summary.append(
            [
                i,
                f"{wins}/{len(group)}",
                issues,
                fmt(total, 4),
                fmt(total / wins if total is not None and wins else None, 4),
                fmt(median(times) if times and None not in times else None, 1),
                fmt(median(tokens) if tokens and None not in tokens else None),
            ]
        )
        records = [
            r["metadata"]["system1"]
            for r in group.values()
            if "system1" in r["metadata"]
        ]
        if records:
            observed = sum("efforts" in s for s in records)
            selectors.append([i, f"{observed}/{len(group)}", *selector_stats(records)])
        if i and config["import_path"]:
            comparisons.append(compare(i, groups[0], group))

    incomplete = sum(bool(r["issue"]) for r in rows)
    if incomplete:
        parts.append(
            f'<p class="error">Incomplete comparison: {incomplete} flagged attempts. Raw passes include flagged results; paired estimates exclude affected pairs.</p>'
        )
    table(
        "Variant|Raw passes|Flagged|Est. $|$/pass|Shared median s|Shared median reasoning tokens",
        summary,
    )
    parts.append(
        "<p>Estimates cover reported main usage only. Unknown costs and flagged attempts suppress totals. Seconds exclude setup, measurement and grading. Zero reasoning counts may mean missing data; shown as — and not used for comparisons.</p>"
    )
    if len(set(models.values())) > 1:
        outcomes = defaultdict(Counter)
        for r in rows:
            result = "invalid" if r["issue"] else r["status"]
            outcomes[r["task"], r["variant"]][result] += 1

        task_results = []
        for task in sorted({r["task"] for r in rows}):
            cells = [task]
            for i in models:
                counts = outcomes[task, i]
                valid = counts.total() - counts["invalid"]
                cells.append(
                    f"{counts['pass']}/{valid} · {counts['timeout']} timeout · {counts['invalid']} invalid"
                )
            task_results.append(cells)
        coverage = ["Cost coverage (clean estimates / attempts)"]
        for i in models:
            group = groups[i]
            known = sum(
                r["cost"] is not None and not r["issue"] for r in group.values()
            )
            coverage.append(f"{known}/{len(group)}")
        parts.append(
            "<h2>Passes by task and model</h2><p>Passes / valid attempts. Timeouts count as failures; flagged attempts count only as invalid.</p>"
        )
        table(
            ["Task", *(f"{i} · {model}" for i, model in models.items())],
            [*task_results, coverage],
        )
    if comparisons:
        parts.append(
            "<h2>Paired differences vs variant 0</h2><p>Candidate minus baseline. Success uses clean pairs, including timeouts as failures. Resource differences use only shared passes for that pair. Each task has equal weight. Brackets: exploratory 95% task bootstrap interval (5+ tasks).</p>"
        )
        table(
            "Variant|Clean pairs|Δ pass pp|New passes|Regressions|Shared passes|Δ s|Δ reasoning tokens|Δ est. $",
            comparisons,
        )

    selector_columns = (
        "Accepted|Nonaccepted|Native selections|Unpaired/invalid|HTTP steps + warmups|"
        "Step ms|Raises / immediate returns|Accepted efforts"
    )
    if selectors:
        parts.append(
            "<h2>System1 · root thread</h2><p>Includes degraded attempts. Accepted fraction uses completed ordinary decisions. Native selections are not application receipts. Step time is cumulative, already inside agent time. HTTP counts are not billed costs.</p>"
        )
        table("Variant|Logs / trials|" + selector_columns, selectors)

    parts.append("<h2>Attempts</h2>")
    table(
        "Task|Repeat|Variant|Result|Issues|Seconds|Reasoning tokens|Est. $|+ Python LOC|Δ complexity",
        (
            [
                r["task"],
                r["repeat"],
                r["variant"],
                r["status"],
                r["issue"] or "—",
                fmt(r["seconds"], 1),
                fmt(r["reasoning"]),
                fmt(r["cost"], 4),
                fmt(r["added"]),
                fmt(r["complexity"]),
            ]
            for r in rows
        ),
    )
    if selectors:
        table(
            "Task|Repeat|Variant|" + selector_columns,
            (
                [
                    r["task"],
                    r["repeat"],
                    r["variant"],
                    *selector_stats([r["metadata"]["system1"]]),
                ]
                for r in rows
                if "system1" in r["metadata"]
            ),
        )
    path = directory / "report.html"
    path.write_text("\n".join(parts))
    print(path)
    return incomplete
