"""Verify recovered records from paid runs without making any provider requests."""

import hashlib
import json
import re

PROBLEMS = {
    "routing": {
        "prompt": """Find the cheapest directed route from O to D within 7 hours.
Each leg shows (cost, hours); sum both over the route. No unlisted legs.
Return a JSON object with route (array of node names, including O and D),
cost (integer), and hours (integer).""",
        "facts": (
            "routing-sheet O legs: O to M (6,4), O to N (4,5), O to P (7,2).",
            "routing-sheet M legs: M to N (1,1), M to P (2,2), M to D (10,2).",
            "routing-sheet N legs: N to P (1,1), N to D (3,3).",
            "routing-sheet P leg: P to D (3,1).",
        ),
        "answer": {"route": ["O", "N", "P", "D"], "cost": 8, "hours": 7},
    },
    "blend": {
        "prompt": """Find the minimum-cost blend using nonnegative whole liters of
A, B, C. Meet the archived exact volume and minimum total quality points, and
respect each stock limit. Total cost and quality sum the per-liter values.
Return a JSON object with A, B, C, cost, and points (all integers).""",
        "facts": (
            "blend-sheet A: stock 8 liters, cost 3 per liter, 4 points per liter.",
            "blend-sheet B: stock 7 liters, cost 6 per liter, 8 points per liter.",
            "blend-sheet C: stock 8 liters, cost 10 per liter, 13 points per liter.",
            "blend-sheet order: exactly 14 liters; minimum 100 total quality points.",
        ),
        "answer": {"A": 8, "B": 2, "C": 4, "cost": 76, "points": 100},
    },
    "schedule": {
        "prompt": """Schedule all four jobs on one machine without interruption or overlap.
Time starts at 0 and all jobs must finish by time 12. Honor each release time.
Minimize total weighted tardiness: sum weight * max(0, finish - due) over the jobs.
Return a JSON object with order (array of job names), finish (array of integer
finish times in that same order), and penalty (integer).""",
        "facts": (
            "schedule-sheet job A: release 0, duration 3, due 4, weight 3.",
            "schedule-sheet job B: release 1, duration 4, due 7, weight 5.",
            "schedule-sheet job C: release 0, duration 2, due 1, weight 4.",
            "schedule-sheet job D: release 5, duration 3, due 10, weight 2.",
        ),
        "answer": {
            "order": ["C", "A", "B", "D"],
            "finish": [2, 5, 9, 12],
            "penalty": 21,
        },
    },
}


def score_problem(case, reply):
    if reply is None:
        return {"correct": 0, "status": "no final answer"}
    reply = reply.strip()
    fence = re.fullmatch(r"```(?:json)?\s*\n(.*?)\n```", reply, re.DOTALL)
    try:
        actual = json.loads(fence[1] if fence else reply)
    except ValueError:
        return {"correct": 0, "status": "final answer is not JSON"}
    expected = PROBLEMS[case]["answer"]
    correct = json.dumps(actual, sort_keys=True) == json.dumps(expected, sort_keys=True)
    return {"correct": int(correct), "status": "correct" if correct else "incorrect"}


def score(home, case, messages, offsets):
    # Match the actual tool outputs, not the model's success claim. The root
    # already contains the setup reset, so recovery needs a second checkpoint.
    log = (home.parent / "log").read_text()
    search_ids = set(re.findall(r"tool_name=recallsearch_contents call_id=(\S+)", log))
    calls = {}
    pages = []
    resets = 0
    for path in (home / "sessions").rglob("*.jsonl"):
        with path.open("rb") as stream:
            stream.seek(offsets.get(path, 0))
            for line in stream:
                row = json.loads(line)
                if row["type"] == "compacted":
                    resets += 1
                if row["type"] != "response_item":
                    continue
                item = row["payload"]
                if item["type"] == "function_call" and item["call_id"] in search_ids:
                    calls[item["call_id"]] = json.loads(item["arguments"])
                if (
                    item["type"] != "function_call_output"
                    or item.get("call_id") not in calls
                ):
                    continue
                request = calls.pop(item["call_id"])
                if case != "reset" and request.get("agent_name") != "/root/archive":
                    raise ValueError("Wrong peer")
                if case not in PROBLEMS and request.get("cursor") != (
                    pages[-1]["next_cursor"] if pages else None
                ):
                    raise ValueError("Broken cursor chain")
                pages.append(json.loads(item["output"]))

    if case in PROBLEMS:
        previews = [hit["truncated_content"] for page in pages for hit in page["items"]]
        if calls or not all(
            any(fact in preview for preview in previews)
            for fact in PROBLEMS[case]["facts"]
        ):
            raise ValueError("Missing problem facts")
        return hashlib.sha256(json.dumps(pages, sort_keys=True).encode()).hexdigest()

    if calls or len(pages) != (3 if case == "pages" else 1):
        raise ValueError("Incomplete search")
    hits = [hit for page in pages for hit in page["items"]]
    if case == "dense":
        # 12 characters of label followed by 14 repeats of 7 + 64 characters.
        # Only nine previews plus the continuation fit in the 4000-byte response.
        if [hit["match_start_chars"] for hit in hits] != list(range(936, 367, -71)):
            raise ValueError("Wrong dense match positions")
    else:
        count = 9 if case == "pages" else 1
        if [hit["truncated_content"][:12].strip() for hit in hits] != [
            f"ledger-{messages - 1 - i:05d}" for i in range(count)
        ]:
            raise ValueError("Wrong ledger sequence")
        if case == "reset" and (
            resets != 1
            or log.find("tool_name=new_context")
            > log.find("tool_name=recallsearch_contents")
        ):
            raise ValueError("Missing context reset")
    return hashlib.sha256(json.dumps(pages, sort_keys=True).encode()).hexdigest()
