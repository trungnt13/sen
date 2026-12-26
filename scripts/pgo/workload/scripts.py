"""Synthetic project files and scripted conversations. Sizes follow aggregate usage statistics."""

import json
import random

from server import call, function, message

# Saved result sizes in characters, small to large, and how often each occurs.
SIZES = (400, 1500, 3300, 6000, 12000, 23000, 38000)
WEIGHTS = (22, 20, 20, 16, 11, 7, 4)
HEAVY = (12, 14, 18, 19, 17, 12, 8)  # For conversations that grow past 250k tokens.
FINAL_TOKENS = (80, 163, 163, 260, 437)


class Project:
    """A deterministic source tree, so every tool result can be checked."""

    def __init__(self, root, seed):
        self.root = root
        rng = self.rng = random.Random(seed)
        parts = "ar bel cor dan el fin gar hol im jun kel lor min nor ol par quin ras sol tir ur ven wex yor zan".split()
        self.words = [
            "".join(rng.choices(parts, k=rng.choice((1, 2, 2, 3)))) for _ in range(1500)
        ]
        self.sources, self.batches = [], []
        for name in ("src", "data", "logs", "state"):
            (root / name).mkdir()
        for i in range(48):
            path = root / "src" / f"{self.word()}_{i}.rs"
            path.write_text(
                "\n".join(self.code() for _ in range(rng.randint(500, 2600))) + "\n"
            )
            self.sources.append(str(path.relative_to(root)))
        for i in range(16):
            rows = [
                {
                    "tool": rng.choice(("read", "search", "shell", "write")),
                    "ms": rng.randint(1, 900),
                    "path": f"{self.word()}/{self.word()}",
                    "note": self.prose(8),
                }
                for _ in range(rng.randint(200, 900))
            ]
            path = root / "data" / f"batch_{i}.jsonl"
            path.write_text(
                "".join(json.dumps(row, ensure_ascii=False) + "\n" for row in rows)
            )
            total = {}
            for row in rows:
                total[row["tool"]] = total.get(row["tool"], 0) + row["ms"]
            self.batches.append((f"data/batch_{i}.jsonl", total))
        for i in range(12):
            (root / "logs" / f"run_{i}.log").write_text(
                "".join(
                    f"2026-01-{i + 1:02}T{n // 3600 % 24:02}:{n // 60 % 60:02}:{n % 60:02}Z {rng.choice(('INFO', 'DEBUG', 'WARN'))} {self.word()}::{self.word()} → {self.prose(9)} “{self.word()}”\n"
                    for n in range(rng.randint(400, 2500))
                )
            )

    def word(self):
        return self.rng.choice(self.words)

    def prose(self, count):
        return " ".join(self.rng.choices(self.words, k=count))

    def code(self):
        rng, word = self.rng, self.word
        return rng.choice(
            (
                lambda: (
                    f"    let {word()} = self.{word()}.{word()}(&{word()}, {rng.randint(0, 4096)})?;"
                ),
                lambda: (
                    f"pub fn {word()}_{word()}({word()}: &str, {word()}: usize) -> Result<{word().title()}> {{"
                ),
                lambda: f"    // {self.prose(rng.randint(5, 14))}.",
                lambda: f'    assert_eq!({word()}["{word()}"], "{self.prose(3)}\\n");',
                lambda: "}",
                lambda: "",
                lambda: (
                    f"        {word().title()}::{word().title()} {{ {word()}, .. }} => Some({word()}.len()),"
                ),
            )
        )()

    def text(self, tokens):
        """Markdown prose as a model writes it."""
        out = []
        while sum(map(len, out)) < tokens * 4:
            out.append(
                self.rng.choice(
                    (
                        lambda: f"- **{self.word().title()}:** {self.prose(14)}.\n",
                        lambda: f"{self.prose(22).capitalize()}.\n\n",
                        lambda: (
                            f"See {self.rng.choice(self.sources)}:{self.rng.randint(1, 400)} for {self.prose(5)}.\n"
                        ),
                    )
                )()
            )
        return "".join(out)


class Author:
    """Builds the steps of one conversation. A step returns (items, text its result must contain)."""

    def __init__(self, project, seed, name, weights=WEIGHTS):
        self.project, self.name, self.weights = project, name, weights
        self.rng = random.Random(f"{seed}:{name}")
        self.serial = 0
        self.file = project.root / "state" / f"{name}.rs"
        self.file.write_text(
            "// counter\nconst VALUE: usize = 0;\n"
            + "\n".join(project.code() for _ in range(60))
            + "\n"
        )

    def size(self):
        return self.rng.choices(SIZES, self.weights)[0]

    def token(self):
        self.serial += 1
        return f"ok:{self.name}:{self.serial}"

    def cell(self, code, expect=None, note=None):
        token = expect or self.token()
        if not expect:
            code += f"\ntext({json.dumps(token)});"
        items = [message(self.project.text(30), "commentary")] if note else []
        return lambda _: ([*items, call(code)], token)

    def final(self, tokens=None):
        text = self.project.text(tokens or self.rng.choice(FINAL_TOKENS))
        return lambda _: ([message(text)], None)

    def command(self, size):
        """A read, search or Git command that prints about size characters."""
        rng, project = self.rng, self.project
        source = rng.choice(project.sources)
        start = rng.randint(1, 60)
        prefix = rng.choice(("let", "pub", "self", "Some", "assert"))
        return rng.choice(
            (
                f"sed -n '{start},{start + size // 45}p' {source}",
                f"rg -n --no-heading --sort path '{prefix}' src | head -c {size}",
                f"rg -n 'WARN|{project.word()}' logs --sort path | head -c {size}",
                f"git show --stat -p HEAD~{rng.randint(1, 3)} | head -c {size}",
                f"cat {source} | head -c {size} && git status --short | head -20",
                f"tail -c {size} logs/run_{rng.randint(0, 11)}.log && ls -la src | head -5",
            )
        )

    def read(self):
        options = {"cmd": self.command(self.size()), "max_output_tokens": 12000}
        return self.cell(
            f"const result = await tools.exec_command({json.dumps(options)});\n"
            "if (result.exit_code !== 0) throw new Error(JSON.stringify(result));\n"
            "text(result.output);",
            note=self.rng.random() < 0.15,
        )

    def parallel(self, width=None):
        width = width or self.rng.choice((2, 2, 2, 3, 3, 6))
        commands = [self.command(self.size() // 2) for _ in range(width)]
        return self.cell(
            f"const commands = {json.dumps(commands, indent=2)};\n"
            "const results = await Promise.allSettled(commands.map(cmd =>\n"
            "  tools.exec_command({cmd, max_output_tokens: 6000})\n));\n"
            "for (const [index, result] of results.entries()) {\n"
            "  if (result.status !== 'fulfilled') throw result.reason;\n"
            "  text('## ' + commands[index] + '\\n' + result.value.output);\n}"
        )

    def loop(self):
        files = self.rng.sample(self.project.sources, self.rng.randint(2, 4))
        return self.cell(
            f"const files = {json.dumps(files)};\nconst summary = {{}};\n"
            "for (const file of files) {\n"
            "  const result = await tools.exec_command({cmd: 'wc -l ' + file + ' && head -c 2500 ' + file});\n"
            "  const [count, ...lines] = result.output.split('\\n');\n"
            "  summary[file] = {count: Number.parseInt(count), functions: lines.filter(line => line.startsWith('pub fn')).slice(0, 12)};\n"
            "}\ntext(JSON.stringify(summary, null, 1));"
        )

    def script(self):
        path, total = self.rng.choice(self.project.batches)
        expected = json.dumps(total, sort_keys=True)
        program = (
            "import collections, json, sys\ntotals = collections.Counter()\n"
            f"with open({path!r}) as rows:\n    for line in rows:\n        row = json.loads(line)\n"
            f"        # {self.project.prose(self.rng.choice((8, 30, 160)))}\n"
            "        totals[row['tool']] += row['ms']\nprint(json.dumps(totals, sort_keys=True))\n"
        )
        return self.cell(
            f"const program = {json.dumps(program)};\n"
            'const result = await tools.exec_command({cmd: "python3 - <<\'PY\'\\n" + program + "PY"});\n'
            "text(result.output);",
            expect=expected,
        )

    def patch(self):
        """Raise a counter. The step reads the file when it runs, because steps can be reordered."""

        def step(thread):
            old = int(self.file.read_text().split("= ", 1)[1].split(";")[0])
            body = (
                f"*** Begin Patch\n*** Update File: {self.file}\n@@\n // counter\n"
                f"-const VALUE: usize = {old};\n+const VALUE: usize = {old + 1};\n*** End Patch"
            )
            return self.cell(
                f"text(await tools.apply_patch({json.dumps(body)}));\n"
                f"const check = await tools.exec_command({{cmd: {json.dumps(f'rg -n VALUE {self.file}')}}});\ntext(check.output);",
                expect=f"usize = {old + 1};",
            )(thread)

        return step

    def failure(self):
        return self.cell(
            "const first = await tools.exec_command({cmd: 'rg -n absent src/missing.rs'});\n"
            "if (first.exit_code === 0) throw new Error('Expected a failure');\n"
            f"text('exit ' + first.exit_code + ' ' + first.output);\n"
            f"const second = await tools.exec_command({{cmd: {json.dumps(self.command(1500))}}});\ntext(second.output);"
        )

    def poll(self):
        """A command that outlives its first wait, then a rejoin."""
        token = self.token()
        return self.cell(
            f'const started = await tools.exec_command({{cmd: "for i in 1 2 3; do echo step $i; sleep 0.3; done; echo {token}", yield_time_ms: 250}});\n'
            "if (started.session_id === undefined) throw new Error(JSON.stringify(started));\ntext(started.output);\n"
            "const rest = await tools.write_stdin({session_id: started.session_id, chars: '', reason: 'Wait for the audit to finish.'});\ntext(rest.output);",
            expect=token,
        )

    def terminal(self):
        return self.cell(
            "const started = await tools.exec_command({cmd: \"python3 -c 'print(input()[::-1])'\", tty: true, yield_time_ms: 250});\n"
            "const rest = await tools.write_stdin({session_id: started.session_id, chars: 'desrever\\n', yield_time_ms: 5000, reason: 'Answer the prompt.'});\ntext(rest.output);",
            expect="reversed",
        )

    def large(self):
        return self.cell(
            "const result = await tools.exec_command({cmd: 'cat logs/*.log | head -c 200000', max_output_tokens: 9000});\ntext(result.output);"
        )

    def yielded(self):
        """A cell that yields; the next response waits for it by ID."""
        token = self.token()
        first = call(
            f"text('started');\nyield_control();\nconst result = await tools.exec_command({{cmd: 'sleep 0.4; echo {token}'}});\ntext(result.output);"
        )

        def wait(thread):
            cell = thread.output.split("cell ID ", 1)[1].split()[0]
            return [
                function(
                    "wait",
                    {
                        "cell_id": cell,
                        "reason": "Finish the audit.",
                        "yield_time_ms": 10000,
                    },
                )
            ], token

        return [lambda _: ([first], "cell ID "), wait]

    def memory(self):
        token = self.token()
        return lambda _: (
            [
                function(
                    "write_file",
                    {
                        "path": "/root/notes/checkpoint",
                        "text": token + " " + self.project.prose(120),
                    },
                    "memo",
                )
            ],
            "checkpoint",
        )

    def recall(self):
        return lambda _: (
            [function("list_items", {"limit": 20, "recent_first": True}, "recall")],
            None,
        )

    def new_context(self):
        return lambda _: ([function("new_context", {})], None)

    def spawn(self, *children):
        specs = [
            {
                "task_name": name,
                "message": f"[[pgo:{name}:0]] {self.project.prose(60)}",
                "fork_turns": fork,
                "model": model,
                **({"agent_type": role} if role else {}),
            }
            for name, fork, model, role in children
        ]
        return self.cell(
            f"const specs = {json.dumps(specs, indent=1)};\nconst spawned = await Promise.all(specs.map(spec => tools.agents__spawn_agent(spec)));\ntext(JSON.stringify(spawned));",
            expect=children[-1][0],
        )

    def followup(self, name, turn):
        body = {
            "target": name,
            "message": f"[[pgo:{name}:{turn}]] {self.project.prose(40)}",
        }
        return self.cell(
            f"text(JSON.stringify(await tools.agents__followup_task({json.dumps(body)})));"
        )

    def join(self):
        """Wait once per response until every subagent is done.

        Waiting in a loop inside one cell would spin: pending agent messages end each
        wait at once, and only the next response takes them.
        """
        step = self.cell(
            "const running = async () => (await tools.agents__list_agents({})).agents.filter(agent =>\n"
            "  agent.agent_name !== '/root' && ['running', 'pending_init'].includes(agent.agent_status));\n"
            "if ((await running()).length) await tools.agents__wait_agent({reason: 'Collect the audits.', timeout_ms: 60000});\n"
            "const left = await running();\ntext(left.length ? 'Still running: ' + left.length : 'all agents finished');",
            expect="all agents finished",
        )
        step.repeat = True
        return step

    def post(self, new=None):
        body = {
            "text": f"{self.name} {self.project.prose(50)}",
            **({"new_channel_name": new} if new else {"channel_name": "audit"}),
        }
        return self.cell(
            f"text(JSON.stringify(await tools.agents__post({json.dumps(body)})));"
        )

    def board(self):
        return self.cell(
            f"const found = await tools.agents__search_posts({{query: {json.dumps(self.name)}, limit: 5}});\ntext(JSON.stringify(found));\n"
            "text(JSON.stringify(await tools.agents__get_channels({})));"
        )

    def lookup(self, number):
        return self.cell(
            f"const found = await tools.tool_search({{query: 'inventory lookup {number}'}});\ntext(JSON.stringify(found).slice(0, 4000));\n"
            f"const result = await tools.mcp__fixture__lookup_{number}({{key: 'k{number}', limit: 3}});\ntext(JSON.stringify(result));",
            expect=f"value-k{number}",
        )

    def step(self):
        """One ordinary step in the observed proportions."""
        kinds = (
            self.read,
            self.parallel,
            self.loop,
            self.script,
            self.patch,
            self.failure,
        )
        return self.rng.choices(kinds, (57, 12, 12, 8, 6, 5))[0]()

    def turn(self, count, *extra):
        """A turn with count responses, the last one final.

        Extra steps are spread through it in order. A list of steps stays together.
        """
        groups = [item if isinstance(item, list) else [item] for item in extra]
        ordinary = max(0, count - 1 - sum(map(len, groups)))
        steps, added = [], 0
        for index, group in enumerate(groups, 1):
            until = index * ordinary // (len(groups) + 1)
            steps += [self.step() for _ in range(until - added)] + group
            added = until
        steps += [self.step() for _ in range(ordinary - added)]
        return [*steps, self.final()]
