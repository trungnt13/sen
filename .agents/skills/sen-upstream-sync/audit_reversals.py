#!/usr/bin/env python3
"""List upstream behavior changes that a sync merge reversed together with their checks."""

import argparse
import codecs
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
# Imports, comments and snapshot headers do not identify a behavior.
NOISE = re.compile(
    r"\W*$|(pub(\(\w+\))? )?(use|mod) |//|#\[|(source|expression|assertion_line): "
)
# Shorter lines repeat too often to match, except inside an assertion.
SHORT = 12
WHOLE_FILE = 1_000_000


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
            self.cache[path] = [line.strip() for line in text.split("\n")]
        return self.cache[path]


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


def patch_path(raw: str) -> str:
    """Decode a path from a ---/+++ header, dropping its a/ or b/ prefix."""
    raw = raw[4:].removesuffix("\t")
    if raw.startswith('"'):
        raw = codecs.escape_decode(raw[1:-1].encode())[0].decode(errors="replace")
    return raw if raw == "/dev/null" else raw[2:]


def changes(*args: str, context: int = 0):
    """Yield (commit, title, path, sign, line, number, asserts) for each changed line.

    asserts is true for a line that belongs to an assertion, including one whose
    opening line is unchanged. That needs enough context to reach the opening line.
    """
    commit = title = path = old = ""
    in_hunk = False
    number = {"-": 0, "+": 0}
    # Indentation of the assertion still open on each side.
    opened: dict[str, int | None] = {"-": None, "+": None}
    options = ("--no-ext-diff", "--no-renames", f"--unified={context}")
    prefixes = ("--src-prefix=a/", "--dst-prefix=b/")
    # Whole-file patches are large, so read them as a stream.
    patch = subprocess.Popen(
        ["git", *args, *options, *prefixes],
        stdout=subprocess.PIPE,
        encoding="utf-8",
        errors="replace",
    )
    for raw in patch.stdout:
        raw = raw.removesuffix("\n")
        if raw.startswith("\x01"):
            commit, title = raw[1:].split(" ", 1)
            in_hunk = False
        elif raw.startswith("diff --git "):
            in_hunk = False
        elif hunk := re.match(r"@@ -(\d+)\S* \+(\d+)", raw):
            in_hunk = True
            number = {"-": int(hunk[1]), "+": int(hunk[2])}
            opened = {"-": None, "+": None}
        elif not in_hunk and raw.startswith("--- "):
            old = patch_path(raw)
        elif not in_hunk and raw.startswith("+++ "):
            path = patch_path(raw)
            path = old if path == "/dev/null" else path
        elif in_hunk and raw[:1] in ("+", "-", " "):
            text = raw[1:]
            line = text.strip()
            indent = len(text) - len(text.lstrip())
            asserts = False
            for side in "-+" if raw[0] == " " else raw[0]:
                start = opened[side]
                if line and start is not None and indent <= start:
                    opened[side] = None
                    # The closing line still belongs to the assertion.
                    asserts = not CHECK.search(line) and line[0] in ")]}"
                if CHECK.search(line):
                    asserts = True
                    if opened[side] is None and line.count("(") > line.count(")"):
                        opened[side] = indent
                asserts |= opened[side] is not None
                at = number[side]
                number[side] += 1
            if raw[0] != " " and not NOISE.match(line):
                if asserts or len(line) >= SHORT:
                    yield commit, title, path, raw[0], line, at, asserts
    if patch.wait():
        raise SystemExit(f"git {args[0]} failed")


def renames(before: str, after: str) -> dict[str, str]:
    fields = git("diff", "-z", "--name-status", "-M", "--diff-filter=R", before, after)
    parts = fields.split("\0")[:-1]
    return dict(zip(parts[1::3], parts[2::3]))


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
    if args.limit < 0:
        parser.error("--limit must not be negative")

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
    for _, _, path, sign, line, _, _ in changes("diff", sen.rev, result.rev):
        if sign == "+":
            added_elsewhere[line].add(path)

    titles, source_lines, has_check = {}, Counter(), set()
    touched = defaultdict(lambda: {"source": {}, "check": {}})
    excluded, moved = Counter(), defaultdict(Counter)
    sen_renames, result_renames = (
        renames(base.rev, sen.rev),
        renames(sen.rev, result.rev),
    )
    log = (
        "log",
        "-p",
        "--no-merges",
        "--format=%x01%H %s",
        f"{sen.rev}..{upstream.rev}",
    )
    for commit, title, path, sign, line, number, asserts in changes(
        *log, context=WHOLE_FILE
    ):
        titles[commit] = title
        if SKIP.search(path):
            continue
        test = bool(TEST.search(path))
        if test and not (path.endswith(".snap") or asserts):
            continue
        if test:
            has_check.add(commit)
        else:
            source_lines[commit] += 1
        sen_path = sen_renames.get(path, path)
        result_path = result_renames.get(sen_path, sen_path)
        in_upstream = count(upstream, path, line)
        in_sen = count(sen, sen_path, line)
        in_result = count(result, result_path, line)
        if sign == "+":
            reversed_ = in_upstream > in_result and in_result <= in_sen
        else:
            reversed_ = in_upstream < in_result and in_result >= in_sen
        if not reversed_:
            continue
        if path in base.paths and sen_path not in sen.paths:
            excluded[commit] += 1
            continue
        # Git merges into the renamed file when SEN moved it.
        auto_path = sen_path if sen_path in auto.paths else path
        if sign == "+":
            kept = outside_conflicts(auto.lines(auto_path)).count(line)
            clean = kept > in_result
            moved[commit].update(added_elsewhere[line] - {result_path})
        else:
            clean = count(auto, auto_path, line) < in_result
        kind = "check" if test else "source"
        place = f"{commit[:10]}{'' if sign == '+' else '^'}:{path}:{number}"
        if result_path != path:
            place += f" (now {result_path})"
        touched[commit][kind].setdefault((path, sign, line), (place, clean))

    found = [c for c, hit in touched.items() if hit["source"] and hit["check"]]
    cited, status = ({}, "skipped") if args.offline else backlog()

    def issues(commit: str) -> list[str]:
        number = re.search(r"\(#(\d+)\)$", titles[commit])
        return cited.get(number[1], []) if number else []

    def likely_move(commit: str) -> str:
        """Name the file that now holds most of the dropped lines, if there is one."""
        keys = [*touched[commit]["source"], *touched[commit]["check"]]
        dropped = sum(sign == "+" for _, sign, _ in keys)
        # Break ties by path so repeated audits agree.
        count, path = max(((n, p) for p, n in moved[commit].items()), default=(0, ""))
        return path if count * 2 > dropped else ""

    def rank(commit: str) -> tuple:
        # An old assertion that survived its replacement is the strongest sign of a reversal.
        checks = [
            key for key in touched[commit]["check"] if not key[0].endswith(".snap")
        ]
        inverted = any(sign == "-" for _, sign, _ in checks)
        share = len(touched[commit]["source"]) / source_lines[commit]
        return (bool(likely_move(commit)), not checks, not inverted, -share, commit)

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
            f"{excluded[commit]} lines in files SEN removed"
        )
        if target := likely_move(commit):
            print(f"  possible move: most dropped lines also appear in {target}")
        if issues(commit):
            print(f"  previously tracked: {', '.join(issues(commit))}")
        for kind in ("source", "check"):
            files = defaultdict(list)
            for hit in touched[commit][kind].items():
                files[hit[0][0]].append(hit)
            # One location per file keeps small fixes visible beside large refactors.
            paths = sorted(files, key=lambda path: (path.endswith(".snap"), path))
            for path in paths[:FILES]:
                (_, sign, line), (place, clean) = max(
                    files[path], key=lambda hit: len(hit[0][2])
                )
                verb = "dropped" if sign == "+" else "kept old"
                how = "auto-merged hunk" if clean else "conflict"
                more = (
                    f" (+{len(files[path]) - 1} lines)" if len(files[path]) > 1 else ""
                )
                print(f"  {kind} {verb} ({how}) {place}{more}: {line[:90]}")
            if len(paths) > FILES:
                print(f"  {kind}: {len(paths) - FILES} more files")
    if len(fresh) > args.limit:
        print(f"\n{len(fresh) - args.limit} more findings; raise --limit to see them")
    for commit in tracked[: args.limit]:
        print(
            f"\nAlready tracked ({', '.join(issues(commit))}): {commit[:10]} {titles[commit]}"
        )
    if len(tracked) > args.limit:
        print(f"\n{len(tracked) - args.limit} more tracked findings")
    # Partial reversals stay visible as hashes; only some of them lost a fix.
    rest = {c: hit for c, hit in touched.items() if c not in found}
    for label, commits in (
        (
            "Source reversed, checks kept",
            [c for c in rest if rest[c]["source"] and c in has_check],
        ),
        (
            "Source reversed, no check upstream",
            [c for c in rest if rest[c]["source"] and c not in has_check],
        ),
        (
            "Checks reversed, source kept",
            [c for c in rest if not rest[c]["source"]],
        ),
        ("Only files SEN removed", [c for c in excluded if c not in touched]),
    ):
        shown = " ".join(commit[:10] for commit in commits[: args.limit])
        more = len(commits) - args.limit
        print(
            f"\n{label} ({len(commits)}): {shown}{f' +{more} more' if more > 0 else ''}"
        )


if __name__ == "__main__":
    main()
