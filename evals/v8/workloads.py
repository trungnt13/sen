"""Fixed Code Mode workloads. Generate tool fixtures outside the timing window."""

import json
from dataclasses import dataclass


@dataclass(frozen=True)
class Callback:
    reply: bytes
    arguments: bytes = b"{}"

    def matches(self, actual):
        return self.arguments == actual or json.loads(self.arguments) == json.loads(
            actual
        )


@dataclass(frozen=True)
class Phase:
    name: str
    count: int
    source: str
    expected: str | tuple[str, ...] | None  # None means yield and keep the cell alive.
    callbacks: tuple[Callback, ...] = ()
    tool_name: str = "t0"


ROWS = 'Array.from({length:25000},(_,i)=>({file:"abc.txt",line:i,matches:["foo","bar","baz"]}))'
ROW_JSON = json.dumps(
    [
        {"file": "abc.txt", "line": i, "matches": ["foo", "bar", "baz"]}
        for i in range(25000)
    ],
    separators=(",", ":"),
).encode()
INPUT = b'{"rows":' + ROW_JSON + b"}"
LOAD = 'const r=load("rows");text([r.length,r[24999].line,r[0].matches[2]].join(":"))'
CALL = "text(await tools.t0({}))"
HOLD = "yield_control();await new Promise(()=>{})"


# Synthetic fixtures; never replay commands or require session files. For cells
# emitting a single completed command result, the median source/argument/result
# sizes were 485/448/3796 bytes; p95 result size was 23276. Vary only the reply
# for command_tail. Stdout, paired outputs and polls target their own medians
# (6439, 13504 combined and 731 visible bytes, excluding the cell header).
def encoded(value):
    return json.dumps(value, separators=(",", ":"), sort_keys=True).encode()


def command_args(label, files):
    paths = " ".join(f"src/{label}/part{i:02}.rs" for i in range(files))
    return encoded(
        dict(
            cmd=f"rg -n 'fn ' {paths}",
            workdir="/workspace",
            max_output_tokens=10000,
            yield_time_ms=1000,
        )
    )


def command_result(label, lines):
    output = "".join(
        f'src/{label}/part{i:02}.rs:{i + 1}: fn visit() {{ log("sample item {i:04}"); }}\n'
        for i in range(lines)
    )
    return encoded(
        dict(
            chunk_id="a1b2c3",
            exit_code=0,
            original_token_count=len(output) // 4,
            output=output,
            wall_time_seconds=0.125,
        )
    )


def command_case(name, lines, *, stdout=False):
    args = command_args("core", 19)
    reply = command_result("core", lines)
    expr = f"await tools.exec_command({args.decode()})"
    source = f"text(({expr}).output)" if stdout else f"text({expr})"
    expected = json.loads(reply)["output"] if stdout else reply.decode()
    return Phase(name, 100, source, expected, (Callback(reply, args),), "exec_command")


PAIR = tuple(
    Callback(command_result(label, 107), command_args(label, 14))
    for label in ("left", "main")
)
POLL = encoded(
    dict(
        session_id=12345,
        chars="",
        yield_time_ms=1000,
        reason="Wait for the build to finish and inspect the exit code.",
    )
)
POLL_REPLY = command_result("core", 10)


# Each case has a new process. Only phases within a case share a session.
CASES = {
    "command": [command_case("command", 56)],
    "command_tail": [command_case("command_tail", 343)],
    "stdout": [command_case("stdout", 102, stdout=True)],
    "parallel": [
        Phase(
            "parallel",
            100,
            "const results=await Promise.allSettled(["
            + ",".join(f"tools.exec_command({c.arguments.decode()})" for c in PAIR)
            + "]);for(const r of results)text(r.value.output)",
            tuple(json.loads(c.reply)["output"] for c in PAIR),
            PAIR,
            "exec_command",
        )
    ],
    "poll": [
        Phase(
            "poll",
            100,
            f"text(await tools.write_stdin({POLL.decode()}))",
            POLL_REPLY.decode(),
            (Callback(POLL_REPLY, POLL),),
            "write_stdin",
        )
    ],
    "tiny": [Phase("tiny", 100, "text(42)", "42")],
    "call": [Phase("call", 100, CALL, "abc", (Callback(b'"abc"'),))],
    "rows": [
        Phase(
            "rows",
            30,
            'const r=await tools.t0({});text([r.length,r[24999].line,r[0].matches[2]].join(":"))',
            "25000:24999:baz",
            (Callback(ROW_JSON),),
        )
    ],
    "save": [Phase("save", 30, f'store("rows",{ROWS});' + LOAD, "25000:24999:baz")],
    "text": [
        Phase(
            "text",
            30,
            'const s=await tools.t0({});text([s.length,s.charCodeAt(0),s.charCodeAt(s.length-1)].join(":"))',
            "2000000:97:10",
            (Callback(json.dumps(("a" * 79 + "\n") * 25000).encode()),),
        )
    ],
    "load": [
        Phase("prime", 1, f'store("rows",{ROWS});text("ok")', "ok"),
        Phase("load", 30, LOAD, "25000:24999:baz"),
    ],
    "tools": [Phase("tools", 100, "text(Object.keys(tools).length)", "100")],
    "loop": [
        Phase(
            "loop",
            100,
            "let s=0;for(let i=0;i<1000000;i++)s+=i;text(s)",
            "499999500000",
        )
    ],
    "hold": [Phase("hold", 16, HOLD, None)],
    "control": [
        Phase(
            "control",
            15,
            f'const rows={ROWS};if(JSON.stringify({{rows}}).length!==1538900)throw Error("size");'
            + CALL,
            "abc",
            (Callback(b'"abc"'),),
        )
    ],
    "input": [
        Phase(
            "input",
            15,
            f"const rows={ROWS};text(await tools.t0({{rows}}))",
            "abc",
            (Callback(b'"abc"', INPUT),),
        )
    ],
    "mixed": [
        Phase("short", 51, 'text("ok")', "ok"),
        Phase(
            "seed",
            1,
            'const x=Array.from({length:5000},(_,i)=>({id:String(i).padStart(4,"0"),s:"a".repeat(81)}));'
            'store("rows",x);text(JSON.stringify(x).length)',
            "510001",
        ),
        Phase(
            "loadstore",
            25,
            'const x=load("rows");store("rows",x);text(x.length+":"+x[4999].id)',
            "5000:4999",
        ),
        Phase(
            "sort",
            20,
            "const a=Array.from({length:50000},(_,i)=>({id:i,k:(i*16807)%50000}));"
            'a.sort((a,b)=>a.k-b.k);text([a[0].k,a[27182].k,a[49999].k].join(":"))',
            "0:27182:49999",
        ),
        Phase("held", 8, HOLD, None),
    ],
}
