"""Synthetic project files and scripted conversations."""

import json
import random

from server import call, function, message


class Project:
    """Small deterministic tree for searches, Git history and patching."""

    def __init__(self, root):
        self.root = root
        self.rng = random.Random(64103)
        self.words = "read write buffer flush error warning trace build batch line entry tool log".split()
        for name in ("src", "logs", "state"):
            (root / name).mkdir()
        for i in range(12):
            (root / f"logs/run_{i}.log").write_text(
                "".join(f"WARN {n}: {self.prose(12)}\n" for n in range(900))
            )
            (root / f"src/mod_{i}.rs").write_text(
                "".join(
                    f"pub fn run_{n}() {{ let x = Some({n}); }} // {self.prose(8)}\n"
                    for n in range(900)
                )
            )

    def prose(self, count):
        return " ".join(self.rng.choices(self.words, k=count))


class Author:
    """Builds the steps of one conversation. A step returns (items, text its result must contain)."""

    def __init__(self, project, name):
        self.project, self.name = project, name
        self.rng = random.Random(name)
        self.serial = 0
        self.file = project.root / "state" / f"{name}.rs"
        self.file.write_text("// counter\nconst VALUE: usize = 0;\n")

    def token(self):
        self.serial += 1
        return f"ok:{self.name}:{self.serial}"

    def tool(self, name, args, namespace=None, expect=None):
        return lambda _: ([function(name, args, namespace)], expect)

    def cell(self, code, expect=None, note=None):
        token = expect or self.token()
        if not expect:
            code += f"\ntext({json.dumps(token)});"
        items = [message(self.project.prose(30), "commentary")] if note else []
        return lambda _: ([*items, call(code)], token)

    def command(self):
        size = self.rng.choice((400, 1500, 3300, 6000, 12000, 23000, 38000))
        return self.rng.choice(
            (
                f"rg -n --sort path Some src | head -c {size}",
                f"git show --stat -p HEAD~{self.rng.randint(1, 2)} | head -c {size}",
                f"tail -c {size} logs/run_{self.rng.randrange(12)}.log && git status --short",
            )
        )

    def read(self):
        options = {"cmd": self.command(), "max_output_tokens": 12000}
        return self.cell(
            f"const result = await tools.exec_command({json.dumps(options)});\n"
            "if (result.exit_code !== 0) throw new Error(JSON.stringify(result));\n"
            "text(result.output);",
            note=self.rng.random() < 0.15,
        )

    def parallel(self, width=None):
        width = width or self.rng.choice((2, 2, 2, 3, 3, 6))
        commands = [self.command() for _ in range(width)]
        return self.cell(
            f"const commands = {json.dumps(commands, indent=2)};\n"
            "const results = await Promise.allSettled(commands.map(cmd =>\n"
            "  tools.exec_command({cmd, max_output_tokens: 6000})\n));\n"
            "for (const [index, result] of results.entries()) {\n"
            "  if (result.status !== 'fulfilled') throw result.reason;\n"
            "  text('## ' + commands[index] + '\\n' + result.value.output);\n}"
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
            "text('exit ' + first.exit_code + ' ' + first.output);\n"
            f"const second = await tools.exec_command({{cmd: {json.dumps(self.command())}}});\ntext(second.output);"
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

    def spawn(self, *children):
        specs = [
            {
                "task_name": name,
                "message": f"[[pgo:{name}:0]] {self.project.prose(60)}",
                "fork_turns": fork,
                "model": model,
                "agent_type": role,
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

    def turn(self, count, *extra):
        steps = [
            item
            for group in extra
            for item in (group if isinstance(group, list) else [group])
        ]
        choices = (self.read, self.parallel, self.patch)
        for _ in range(count - len(steps) - 1):
            step = self.rng.choices(choices, (8, 2, 1))[0]
            steps.append(step())
        text = self.project.prose(self.rng.choice((80, 160, 260)))
        return [*steps, lambda _: ([message(text)], None)]
