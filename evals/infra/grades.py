"""Summarize verifier checks without copying test names or output."""

import json
from stat import S_ISREG


def verifier_checks(task, directory, rewards):
    if task in (
        "participle-grammar-conflict-analysis",
        "csstree-shorthand-expansion-compression",
    ):
        # DeepSWE scores fixed fail-to-pass and pass-to-pass lists separately.
        # Use the grader's counts, not the raw suites, which may omit checks.
        checks = {}
        for label in ("f2p", "p2p"):
            passed = rewards.get(f"{label}_passed")
            total = rewards.get(f"{label}_total")
            if type(passed) is int and type(total) is int and 0 <= passed <= total > 0:
                checks[label] = [passed, total]
        return checks

    path = directory / "ctrf.json"
    try:
        info = path.lstat()
        if not S_ISREG(info.st_mode) or info.st_size > 4 * 1024 * 1024:
            return {}
        report = json.loads(path.read_bytes())
    except (OSError, ValueError, RecursionError):
        return {}

    try:
        results = report["results"]
        tool = results["tool"]["name"]
        tests = results["tests"]
        passed = results["summary"]["passed"]
        total = results["summary"]["tests"]
    except (KeyError, TypeError):
        return {}

    # regex-log has one substantive check. Other single checks can be startup gates.
    if (
        not isinstance(tool, str)
        or not isinstance(tests, list)
        or type(passed) is not int
        or type(total) is not int
        or not 0 < total == len(tests)
        or (total == 1 and task != "regex-log")
        or not 0 <= passed <= total
    ):
        return {}

    label = {"pytest": "tests", "rewardkit": "criteria"}.get(tool)
    return {label: [passed, total]} if label else {}
