#!/usr/bin/env python3
"""List upstream behavior changes that a sync merge reversed together with their checks."""

import argparse
import json
import re
import subprocess
from collections import Counter, defaultdict

FILES = 6
BACKLOG = "repos/trungnt13/sen/issues/464/sub_issues"
TEST = re.compile(r"(^|/)tests?/|(^|[/_])tests?\.(rs|py|ts)$|\.snap$")
SKIP = re.compile(
    r"\.lock$|(^|/)(BUILD\.bazel|README\.md|docs/|schema/)|\.schema\.json$"
)
CHECK = re.compile(r"assert|expect_|matches!|panic!")
# Short lines, imports, comments and snapshot headers do not identify a behavior.
NOISE = re.compile(
    r".{0,11}$|\W*$|(pub(\(\w+\))? )?(use|mod) |//|#\[|(source|expression|assertion_line): "
)


def git(*args: str, ok: tuple[int, ...] = (0,), stdin: str | None = None) -> str:
    done = subprocess.run(
        ["git", *args],
        input=stdin,
        capture_output=True,
        encoding="utf-8",
        errors="replace",
    )
    if done.returncode not in ok:
        raise SystemExit(f"git {args[0]} failed: {done.stderr.strip()}")
    return done.stdout


class Tree:
    """Text files of one tree, loaded on demand."""

    def __init__(self, rev: str) -> None:
        self.rev = rev
        self.paths = set(git("ls-tree", "-rz", "--name-only", rev).split("\0"))
        self.cache: dict[str, list[str]] = {}

    def lines(self, path: str) -> list[str]:
        if path not in self.cache:
            text = git("show", f"{self.rev}:{path}") if path in self.paths else ""
            self.cache[path] = [line.strip() for line in text.splitlines()]
        return self.cache[path]

    def locate(self, path: str, line: str) -> int:
        return self.lines(path).index(line) + 1


def outside_conflicts(lines: list[str]) -> list[str]:
    kept, inside = [], False
    for line in lines:
        if line.startswith("<<<<<<< "):
            inside = True
        elif line.startswith(">>>>>>> "):
            inside = False
        elif not inside:
            kept.append(line)
    return kept


def changes(*args: str):
    """Yield (commit, title, path, sign, line) for each meaningful changed line."""
    commit = title = path = old = ""
    in_hunk = False
    for raw in git(*args, "--no-ext-diff", "--no-renames", "--unified=0").splitlines():
        if raw.startswith("\x01"):
            commit, title = raw[1:].split(" ", 1)
        elif raw.startswith("diff --git "):
            in_hunk = False
        elif raw.startswith("@@"):
            in_hunk = True
        elif not in_hunk and raw.startswith("--- "):
            old = raw[6:]
        elif not in_hunk and raw.startswith("+++ "):
            path = old if raw == "+++ /dev/null" else raw[6:]
        elif in_hunk and raw[:1] in ("+", "-"):
            line = raw[1:].strip()
            if not NOISE.match(line):
                yield commit, title, path, raw[0], line


def backlog() -> tuple[dict[str, list[str]], str]:
    """Map upstream PR numbers to the SEN backlog items that cite them."""
    done = subprocess.run(
        [
            "gh",
            "api",
            "--paginate",
            BACKLOG,
            "-q",
            ".[] | {number, state, body} | @json",
        ],
        capture_output=True,
        text=True,
    )
    if done.returncode:
        return {}, f"UNAVAILABLE, nothing deduplicated: {done.stderr.strip()}"
    cited = defaultdict(list)
    items = [json.loads(line) for line in done.stdout.splitlines()]
    for item in items:
        for number in set(
            re.findall(r"openai/codex(?:#|/pull/)(\d+)", item["body"] or "")
        ):
            cited[number].append(f"#{item['number']} {item['state']}")
    return cited, f"{len(items)} items read"


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "merge", help="sync merge: first parent SEN, second parent upstream"
    )
    parser.add_argument(
        "--result", help="audit this later revision instead of the merge tree"
    )
    parser.add_argument(
        "--limit", type=int, default=20, help="maximum findings to print"
    )
    parser.add_argument(
        "--offline", action="store_true", help="skip the GitHub backlog lookup"
    )
    args = parser.parse_args()

    parents = git("rev-list", "--parents", "-n1", args.merge).split()[1:]
    if len(parents) != 2:
        raise SystemExit("Expected a merge commit with two parents")
    bases = git("merge-base", "--all", *parents).split()
    if len(bases) != 1:
        raise SystemExit("Expected one merge base")
    automatic = git(
        "merge-tree", "--write-tree", "--no-messages", *parents, ok=(0, 1)
    ).split()[0]
    base, sen, upstream, auto = map(Tree, [bases[0], *parents, automatic])
    result = Tree(git("rev-parse", args.result or args.merge).strip())

    counts: dict[tuple[str, str], Counter] = {}

    def count(tree: Tree, path: str, line: str) -> int:
        key = (tree.rev, path)
        if key not in counts:
            counts[key] = Counter(tree.lines(path))
        return counts[key][line]

    added_elsewhere = defaultdict(set)
    for _, _, path, sign, line in changes("diff", sen.rev, result.rev):
        if sign == "+":
            added_elsewhere[line].add(path)

    titles, source_lines, has_check = {}, Counter(), set()
    touched = defaultdict(lambda: {"source": {}, "check": {}})
    moved, excluded = Counter(), Counter()
    log = (
        "log",
        "-p",
        "--no-merges",
        "--format=%x01%H %s",
        f"{sen.rev}..{upstream.rev}",
    )
    for commit, title, path, sign, line in changes(*log):
        titles[commit] = title
        if SKIP.search(path):
            continue
        test = bool(TEST.search(path))
        if test and not (path.endswith(".snap") or CHECK.search(line)):
            continue
        if test:
            has_check.add(commit)
        else:
            source_lines[commit] += 1
        in_upstream = count(upstream, path, line)
        in_sen, in_result = count(sen, path, line), count(result, path, line)
        if sign == "+":
            reversed_ = in_upstream > in_result and in_result <= in_sen
            where = upstream
        else:
            reversed_ = in_upstream < in_result and in_result >= in_sen
            where = result
        if not reversed_:
            continue
        if path in base.paths and path not in sen.paths:
            excluded[commit] += not test
            continue
        if sign == "+" and added_elsewhere[line] - {path}:
            moved[commit] += not test
            continue
        if sign == "+":
            clean = outside_conflicts(auto.lines(path)).count(line) > in_result
        else:
            clean = count(auto, path, line) < in_result
        kind = "check" if test else "source"
        touched[commit][kind][(path, sign, line)] = (where, clean)

    found = [c for c, hit in touched.items() if hit["source"] and hit["check"]]
    cited, status = ({}, "skipped") if args.offline else backlog()

    def issues(commit: str) -> list[str]:
        number = re.search(r"\(#(\d+)\)$", titles[commit])
        return cited.get(number[1], []) if number else []

    def rank(commit: str) -> tuple:
        # An old assertion that survived its replacement is the strongest sign of a reversal.
        checks = [
            key for key in touched[commit]["check"] if not key[0].endswith(".snap")
        ]
        inverted = any(sign == "-" for _, sign, _ in checks)
        share = len(touched[commit]["source"]) / source_lines[commit]
        return (not checks, not inverted, -share, commit)

    tracked = [c for c in found if any(i.endswith("open") for i in issues(c))]
    fresh = sorted((c for c in found if c not in tracked), key=rank)
    print(f"Range {sen.rev[:10]}..{upstream.rev[:10]}, result {result.rev[:10]}")
    print(
        f"{len(titles)} upstream commits; {len(found)} reversed with their checks; backlog: {status}"
    )
    print("Each match is a review prompt, not proof of a defect.")
    for commit in fresh[: args.limit]:
        print(f"\n{commit[:10]} {titles[commit]}")
        print(
            f"  source lines: {len(touched[commit]['source'])} of {source_lines[commit]} reversed, "
            f"{moved[commit]} now in another file, {excluded[commit]} in files SEN removed"
        )
        if issues(commit):
            print(f"  previously tracked: {', '.join(issues(commit))}")
        for kind in ("source", "check"):
            files = defaultdict(list)
            for hit in touched[commit][kind].items():
                files[hit[0][0]].append(hit)
            # One location per file keeps small fixes visible beside large refactors.
            paths = sorted(files, key=lambda path: (path.endswith(".snap"), path))
            for path in paths[:FILES]:
                (_, sign, line), (where, clean) = max(
                    files[path], key=lambda hit: len(hit[0][2])
                )
                verb = "dropped" if sign == "+" else "kept old"
                how = "auto-merged hunk" if clean else "conflict"
                side = "upstream" if where is upstream else "result"
                more = (
                    f" (+{len(files[path]) - 1} lines)" if len(files[path]) > 1 else ""
                )
                place = f"{side}:{path}:{where.locate(path, line)}"
                print(f"  {kind} {verb} ({how}) {place}{more}: {line[:90]}")
            if len(paths) > FILES:
                print(f"  {kind}: {len(paths) - FILES} more files")
    if len(fresh) > args.limit:
        print(f"\n{len(fresh) - args.limit} more findings; raise --limit to see them")
    for commit in tracked:
        print(
            f"\nAlready tracked ({', '.join(issues(commit))}): {commit[:10]} {titles[commit]}"
        )
    for label, commits in (
        (
            "Source reversed, checks kept",
            [c for c in touched if touched[c]["source"] and c in has_check],
        ),
        (
            "Source reversed, no check upstream",
            [c for c in touched if c not in has_check],
        ),
        (
            "Only moved lines or files SEN removed",
            [c for c in {**moved, **excluded} if c not in touched],
        ),
    ):
        rest = sorted(
            c[:10]
            for c in commits
            if c not in found and (moved[c] or excluded[c] or c in touched)
        )
        print(f"\n{label} ({len(rest)}): {' '.join(rest)}")


if __name__ == "__main__":
    main()
