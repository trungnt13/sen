"""Write a self-contained summary. No prompts, provider responses or keys."""

import json
from html import escape
from statistics import median


def report(directory, rows):
    def fmt(x, digits=0):
        return "—" if x is None else f"{x:.{digits}f}"

    variants = sorted({r["variant"] for r in rows})
    matched = {r["task"] for r in rows}
    for r in rows:
        if r["status"] != "pass":
            matched.discard(r["task"])
    parts = [
        """<!doctype html><meta charset=utf-8><title>SEN evals</title>
<style>body{font:16px system-ui;max-width:1100px;margin:3em auto;color:#183346}
table{width:100%;border-collapse:collapse;font-variant-numeric:tabular-nums}
td,th{text-align:right;padding:.55em;border-bottom:1px solid #ddd}
td:first-child,th:first-child{text-align:left}.pass{color:#08744b}
.fail,.timeout,.error{color:#b12230}pre{white-space:pre-wrap;overflow-wrap:anywhere}
</style><h1>SEN evals</h1>""",
        f"<p>Run {directory.name} · {len(matched)} tasks passed by all variants.</p>",
    ]
    if len(variants) == 2 and json.loads(rows[0]["settings"])["import_path"]:
        baseline = {r["task"]: r["status"] for r in rows if r["variant"] == 0}
        for label, won in (("New passes", True), ("Regressions", False)):
            changed = [
                r["task"]
                for r in rows
                if r["variant"] == 1
                and "error" not in (baseline[r["task"]], r["status"])
                and (r["status"] == "pass") == won
                and (baseline[r["task"]] == "pass") != won
            ]
            parts.append(f"<p>{label}: {escape(', '.join(changed)) or '—'}</p>")
    summary = []
    for i in variants:
        group = [r for r in rows if r["variant"] == i]
        config = json.loads(group[0]["settings"])
        opts = config["kwargs"]
        label = " · ".join(
            filter(
                None,
                [
                    str(i),
                    config["name"] or config["model_name"],
                    (opts.get("hashes") or [""])[0][:10],
                    opts.get("config"),
                ],
            )
        )
        parts.append(
            f"<details><summary>{escape(label)}</summary><pre>{escape(json.dumps(config, indent=2))}</pre></details>"
        )
        wins = sum(r["status"] == "pass" for r in group)
        errors = sum(r["status"] == "error" for r in group)
        costs = [r["cost"] for r in group]
        total = None if None in costs else sum(costs)
        times = [
            r["seconds"]
            for r in group
            if r["task"] in matched and r["seconds"] is not None
        ]
        summary.append(
            [
                i,
                f"{wins}/{len(group)}" if not errors else "Incomplete",
                errors,
                fmt(total, 4),
                fmt(total / wins if total is not None and wins else None, 4),
                fmt(median(times) if times else None, 1),
            ]
        )

    def table(headers, items):
        parts.append(
            "<table><tr>" + "".join(f"<th>{h}</th>" for h in headers) + "</tr>"
        )
        for fields in items:
            parts.append(
                "<tr>"
                + "".join(
                    f'<td class="{escape(str(x))}">{escape(str(x))}</td>'
                    for x in fields
                )
                + "</tr>"
            )
        parts.append("</table>")

    table(
        ["Variant", "Success", "Errors", "Est. $", "$/success", "Matched median s"],
        summary,
    )
    parts.append("""<p>Costs estimate reported SEN usage only, not billing. Helper calls may be missing.
    Unknown cost makes totals unavailable. Time excludes setup and grading.
    Compare added lines and complexity only on shared passes.</p>""")
    table(
        [
            "Task",
            "Variant",
            "Result",
            "Seconds",
            "Est. $",
            "+ Python LOC",
            "Δ complexity",
        ],
        (
            [
                r["task"],
                r["variant"],
                r["status"],
                fmt(r["seconds"], 1),
                fmt(r["cost"], 4),
                fmt(r["added"]),
                fmt(r["complexity"]),
            ]
            for r in rows
        ),
    )
    path = directory / "report.html"
    path.write_text("\n".join(parts))
    print(path)
