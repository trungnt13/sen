"""Verify recovered records from paid runs without making any provider requests."""

import hashlib
import json
import re


def score(home, case):
    # Match the actual tool outputs, not the model's success claim. The root
    # already contains the setup reset, so recovery needs a second checkpoint.
    log = (home.parent / "log").read_text()
    search_ids = set(re.findall(r"tool_name=recallsearch_contents call_id=(\S+)", log))
    calls = {}
    pages = []
    resets = 0
    for path in (home / "sessions").rglob("*.jsonl"):
        with path.open("rb") as stream:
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
                if request.get("cursor") != (
                    pages[-1]["next_cursor"] if pages else None
                ):
                    raise ValueError("Broken cursor chain")
                pages.append(json.loads(item["output"]))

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
            f"ledger-{5999 - i:05d}" for i in range(count)
        ]:
            raise ValueError("Wrong ledger sequence")
        if case == "reset" and (
            resets != 2
            or log.find("tool_name=new_context")
            > log.find("tool_name=recallsearch_contents")
        ):
            raise ValueError("Missing context reset")
    return hashlib.sha256(json.dumps(pages, sort_keys=True).encode()).hexdigest()
