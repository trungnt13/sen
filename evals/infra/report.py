"""Write a self-contained summary. No prompts, provider responses or keys."""

import json
import random
from collections import Counter, defaultdict
from html import escape
from statistics import mean, median

from steps import ACTIVITIES, FLAGS


def fmt(x, digits=0):
    return "—" if x is None else f"{x:.{digits}f}"


def validity(row):
    issues = []
    meta = row["metadata"]
    if row["status"] == "error":
        issues.append(meta.get("exception", "error"))
    if row["status"] == "timeout" and meta.get("artifact") == "ungraded":
        issues.append("missing verifier grade")
    if "audit" in meta:
        audit = meta["audit"]
        events = audit.get("events", {})
        tools = audit.get("tools", {})
        if (
            not events.get("records")
            or events.get("malformed")
            or events.get("calls", 0) > tools.get("calls", 0)
            or tools.get("read_error")
            or tools.get("truncated")
            or tools.get("malformed")
            or not meta.get("behavior")
        ):
            issues.append("incomplete audit")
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
        return ["No log"] + ["—"] * 10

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

    usage = Counter()
    for attempt in attempts:
        usage.update(attempt.get("usage") or {})
    http = tally("requests") + tally("warmups")
    metered = sum(s.get("metered", 0) for s in attempts)
    return [
        f"{ok}/{total} ({ok / total:.0%})" if total else "—",
        distribution(failures),
        distribution(Counter(e for s in attempts for e in s["selected"])),
        tally("missing"),
        f"{tally('requests')} + {tally('warmups')}",
        tally("elapsed_ms"),
        tally("warmup_ms") if all("warmup_ms" in s for s in attempts) else "—",
        f"{metered}/{http}",
        f"{usage['input_tokens']} / {usage['output_tokens']}" if metered else "—",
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


def fraction(n, total):
    return f"{n}/{total} ({n / total:.1%})" if total else "—"


def behavior_stats(records):
    traces = [m["behavior"] for m in records if "behavior" in m]
    usage = [m.get("usage") or m.get("partial_usage") or {} for m in records]
    inputs = sum(u.get("input_tokens", 0) for u in usage)
    cached = sum(u.get("cached_input_tokens", 0) for u in usage)
    turns = [m["turns"] for m in records if "turns" in m]
    counts = Counter()
    for trace in traces:
        for step in trace["steps"]:
            counts.update({k: step[k] for k in ("calls", "returned", "failed")})
            counts[step["activity"]] += 1
            counts.update(step["flags"])
            counts["steps"] += 1
    peaks = [t["peak"] for t in traces if t["peak"] is not None]
    quiet = sum((Counter(t["quiet_usage"]) for t in traces), Counter())
    costs = [t.get("quiet_cost") for t in traces]
    return counts, [
        sum(turns) if turns else "—",
        counts["steps"] or "—",
        counts["calls"] if traces else "—",
        fraction(counts["failed"], counts["returned"]),
        f"{cached / inputs:.1%}" if inputs else "—",
        f"{max(peaks):.2%}" if peaks else "—",
        max((t["longest_quiet"] for t in traces), default="—"),
        f"{quiet['input_tokens']} / {quiet['output_tokens']}" if traces else "—",
        fmt(sum(costs), 6) if costs and None not in costs else "—",
    ]


def report(directory, rows, previous=()):
    groups = defaultdict(dict)
    for r in (*rows, *previous):
        meta = r["metadata"]
        r["artifact"] = meta.get("artifact", "ungraded")
        r["issue"] = validity(r)
        r["diagnostics"] = sorted(
            {d["classification"] for d in meta.get("diagnostics", [])}
        )
        degraded = any(
            c == "transport" or c.startswith("provider_") for c in r["diagnostics"]
        )
        r["infra"] = "degraded" if r["issue"] or degraded else "no issue observed"
        if r["status"] == "error":
            r["infra"] = "invalid"
        r["success"] = 100 * (r["status"] == "pass")
        # Exec also emits zero when the provider omitted the counter.
        r["reasoning"] = (
            r["metadata"].get("usage", {}).get("reasoning_output_tokens") or None
        )
    for r in rows:
        key = r["task"], r["repeat"]
        groups[r["variant"]][key] = r
    matched = set.intersection(
        *(
            {key for key, row in group.items() if row["success"] and not row["issue"]}
            for group in groups.values()
        )
    )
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
    reliability = []
    comparisons = []
    selectors = []
    models = {}
    for i, group in sorted(groups.items()):
        settings = {r["task"]: json.loads(r["settings"]) for r in group.values()}
        config = next(iter(settings.values()))
        opts = config["kwargs"]
        deadlines = {
            task: s["kwargs"].get("timeout", s["override_timeout_sec"])
            for task, s in settings.items()
        }
        if len(set(deadlines.values())) > 1:
            del config["override_timeout_sec"]
            opts.pop("timeout", None)
            config["deadlines"] = deadlines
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
        grades = Counter(r["artifact"] for r in group.values())
        infra = Counter(r["infra"] for r in group.values())
        issues = sum(bool(r["issue"]) for r in group.values())
        costs = [r["cost"] for r in group.values()]
        total = None if issues or None in costs else sum(costs)
        times = [group[k]["seconds"] for k in matched]
        tokens = [group[k]["reasoning"] for k in matched]
        reliability.append(
            [
                i,
                grades["ungraded"],
                sum(r["status"] == "timeout" for r in group.values()),
                infra["degraded"],
                infra["invalid"],
                sum(bool(r["metadata"].get("permissions")) for r in group.values()),
            ]
        )
        summary.append(
            [
                i,
                fraction(wins, len(group) - infra["invalid"]),
                fraction(grades["pass"], grades["pass"] + grades["fail"]),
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
            f'<p class="error">Incomplete comparison: {incomplete} flagged attempts. On-time rates exclude execution errors but include other flagged results; paired estimates exclude affected pairs.</p>'
        )
    table(
        "Variant|On-time passes|Artifact passes / graded|Flagged|Est. $|$/pass|Shared median s|Shared median reasoning tokens",
        summary,
    )
    table("Variant|Ungraded|Timeouts|Degraded|Invalid|Permission issues", reliability)
    parts.append(
        "<p>Artifact grades include submissions recovered after timeout. Only on-time passes count toward success; execution errors are excluded from that rate. "
        "Permission issues are observed denials, not necessarily the cause of failure. "
        "Degraded indicates diagnostic or measurement issues; only flagged attempts are excluded from paired estimates.</p>"
        "<p>Estimates cover reported main usage only. Unknown costs and flagged attempts suppress totals. Seconds exclude setup, measurement and grading. Zero reasoning counts may mean missing data; shown as — and not used for comparisons.</p>"
    )
    if models:
        outcomes = defaultdict(Counter)
        for r in rows:
            counts = outcomes[r["task"], r["variant"]]
            counts["timeout"] += r["status"] == "timeout"
            counts["flagged"] += bool(r["issue"])
            counts["valid"] += not r["issue"]
            counts["pass"] += not r["issue"] and r["status"] == "pass"

        task_results = []
        for task in sorted({r["task"] for r in rows}):
            cells = [task]
            for i in models:
                counts = outcomes[task, i]
                cells.append(
                    f"{counts['pass']}/{counts['valid']} · {counts['timeout']} timeout · {counts['flagged']} flagged"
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
            "<h2>Passes by task and model</h2><p>Passes / valid attempts. Timeouts count as failures; flagged attempts are excluded.</p>"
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
        "Step ms|Warmup ms|Metered / HTTP|Reported input / output|Raises / immediate returns|Accepted efforts"
    )
    if selectors:
        parts.append(
            "<h2>System1 · root thread</h2><p>Includes degraded attempts. Accepted fraction uses completed ordinary decisions. Native selections are not application receipts. Step time is cumulative, already inside agent time. Warmup can overlap. Selector tokens include metered warmups and steps only. HTTP counts are not billed costs.</p>"
        )
        table("Variant|Logs / trials|" + selector_columns, selectors)

    def attempt_table(attempts):
        table(
            "Task|Repeat|Variant|Trial|Execution|Artifact|Infrastructure|Permission issues|Diagnostics|Flags|Seconds|Reasoning tokens|Est. $|+ Python LOC|Δ complexity",
            (
                [
                    r["task"],
                    r["repeat"],
                    r["variant"],
                    r["trial"],
                    "completed" if r["status"] in ("pass", "fail") else r["status"],
                    r["artifact"],
                    r["infra"],
                    ", ".join(r["metadata"].get("permissions", [])) or "—",
                    ", ".join(r["diagnostics"]) or "—",
                    r["issue"] or "—",
                    fmt(r["seconds"], 1),
                    fmt(r["reasoning"]),
                    fmt(r["cost"], 4),
                    fmt(r["added"]),
                    fmt(r["complexity"]),
                ]
                for r in attempts
            ),
        )

    parts.append("<h2>Attempts</h2>")
    attempt_table(rows)
    if previous:
        parts.append(
            "<details><summary>Earlier attempts in retried slots</summary>"
            "<p>Excluded from comparison and totals. Costs may be partial.</p>"
        )
        attempt_table(previous)
        parts.append("</details>")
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
    if any("checks" in r["metadata"] for r in rows):
        parts.append(
            "<h2>Verifier checks</h2><p>Reported checks only, not the score. "
            "DeepSWE separates new behavior (f2p) from regression checks (p2p). "
            "Timeout artifacts do not count as on-time solutions.</p>"
        )
        table(
            "Task|Repeat|Variant|Result|Passed / reported",
            (
                [
                    r["task"],
                    r["repeat"],
                    r["variant"],
                    r["status"],
                    " · ".join(
                        f"{label}: {fraction(*pair)}"
                        for label, pair in r["metadata"].get("checks", {}).items()
                    )
                    or "—",
                ]
                for r in rows
            ),
        )

    if any(
        "usage" in r["metadata"]
        or "turns" in r["metadata"]
        or "partial_usage" in r["metadata"]
        for r in rows
    ):
        parts.append(
            "<h2>Root behavior</h2><p>Totals over available, unflagged attempts, including timeout prefixes. "
            "Step = distinct response with usage. Calls count model-visible invocations, not nested commands. "
            "Failures are detected errors among returned calls. Cache = cached / input tokens. "
            "Peak = largest response input + output as a share of the context window. "
            "Quiet spend covers steps that only polled with no new output or completion.</p>"
        )
        columns = "Turns|Steps|Calls|Failed / returned|Cache|Peak|Max quiet streak|Quiet in / out|Quiet est. $"
        totals, distributions = [], {}
        for i, group in sorted(groups.items()):
            records = [r["metadata"] for r in group.values() if not r["issue"]]
            counts, stats = behavior_stats(records)
            coverage = sum("behavior" in m for m in records)
            totals.append([i, f"{coverage}/{len(records)}", *stats])
            distributions[i] = counts
        table("Variant|Traces / valid|" + columns, totals)
        parts.append(
            "<details><summary>Per attempt, including flagged attempts</summary>"
        )
        table(
            "Task|Repeat|Variant|Result|Trace|" + columns,
            (
                [
                    r["task"],
                    r["repeat"],
                    r["variant"],
                    r["issue"] or r["status"],
                    ("prefix" if r["status"] == "timeout" else "yes")
                    if "behavior" in r["metadata"]
                    else "—",
                    *behavior_stats([r["metadata"]])[1],
                ]
                for r in rows
            ),
        )
        parts.append("</details>")
        if any(c["steps"] for c in distributions.values()):
            parts.append(
                "<h2>Step distribution</h2><p>One activity per step. Flags can overlap and do not prove waste.</p>"
            )
            for label, keys in (("Activity", ACTIVITIES), ("Flag", FLAGS)):
                table(
                    [label, *(f"Variant {i} · steps" for i in distributions)],
                    (
                        [
                            key,
                            *(
                                fraction(c[key], c["steps"])
                                for c in distributions.values()
                            ),
                        ]
                        for key in keys
                    ),
                )
    path = directory / "report.html"
    path.write_text("\n".join(parts))
    print(path)
    return incomplete
