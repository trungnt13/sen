"""Fixed Code Mode workloads. Generate tool fixtures outside the timing window."""

import json
from dataclasses import dataclass, replace
from typing import Literal


@dataclass(frozen=True)
class Callback:
    reply: bytes
    arguments: bytes = b"{}"
    name: str = "t0"

    @property
    def expression(self):
        return f"tools.{self.name}({self.arguments.decode()})"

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


@dataclass(frozen=True)
class Observe:
    name: str
    target: str
    action: Literal["wait", "poll", "terminate"] = "wait"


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


def command_case(name, lines, *, stdout=False, label="core"):
    args = command_args(label, 19)
    reply = command_result(label, lines)
    expr = f"await tools.exec_command({args.decode()})"
    source = f"text(({expr}).output)" if stdout else f"text({expr})"
    expected = json.loads(reply)["output"] if stdout else reply.decode()
    return Phase(name, 100, source, expected, (Callback(reply, args, "exec_command"),))


PAIR = tuple(
    Callback(command_result(label, 107), command_args(label, 14), "exec_command")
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
POLL_CALL = Callback(command_result("core", 10), POLL, "write_stdin")


def search(topic, start):
    # The host delegates discovery. Supply eight synthetic TypeScript declarations,
    # not a ranking engine, credentials or tools from the user's catalog.
    tools = [
        dict(
            name=f"t{i}",
            description=(
                f"Look up {topic} records in collection {i}. Return matching entries with "
                "their display names and a cursor for the next page.\n"
                f"type t{i} = (_: {{ query: string, limit?: number, cursor?: string }}) => any;"
            ),
        )
        for i in range(start, start + 8)
    ]
    return Callback(
        encoded(dict(tools=tools)), encoded(dict(query=topic, limit=8)), "tool_search"
    )


def parallel(name, *callbacks):
    expressions = ",".join(c.expression for c in callbacks)
    return Phase(
        name,
        100,
        f"for(const r of await Promise.all([{expressions}]))text(r)",
        tuple(c.reply.decode() for c in callbacks),
        callbacks,
    )


SEARCH = search("calendar", 10)
SECOND = search("contacts", 20)
COMMAND = command_case("command", 56)
LOOKUP = Phase(
    "search", 100, f"text(await {SEARCH.expression})", SEARCH.reply.decode(), (SEARCH,)
)


# Each case has a new process. Only phases within a case share a session.
CASES = {
    "command": [COMMAND],
    "command_tail": [command_case("command_tail", 343)],
    "stdout": [command_case("stdout", 102, stdout=True)],
    "parallel": [
        Phase(
            "parallel",
            100,
            "const results=await Promise.allSettled(["
            + ",".join(c.expression for c in PAIR)
            + "]);for(const r of results)text(r.value.output)",
            tuple(json.loads(c.reply)["output"] for c in PAIR),
            PAIR,
        )
    ],
    "poll": [
        Phase(
            "poll",
            100,
            f"text(await tools.write_stdin({POLL.decode()}))",
            POLL_CALL.reply.decode(),
            (POLL_CALL,),
        )
    ],
    "parallel_4": [
        parallel(
            "parallel_4",
            *PAIR,
            *(
                Callback(
                    command_result(label, 56), command_args(label, 14), "exec_command"
                )
                for label in ("data", "docs")
            ),
        )
    ],
    "parallel_mixed": [
        parallel(
            "parallel_mixed",
            *COMMAND.callbacks,
            POLL_CALL,
        )
    ],
    "search": [LOOKUP],
    "search_parallel": [parallel("search_parallel", SEARCH, *COMMAND.callbacks)],
    "search_pair": [parallel("search_pair", SEARCH, SECOND)],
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

# Each cycle repeats the entire script before starting the next round.
# A targeted Execute yields with its callback outstanding until the final Wait.
A = replace(command_case("a", 56, label="util"), count=30)
B = replace(LOOKUP, name="b", count=30)
RESUME = Observe("resume", "a")
CASES.update(
    {
        "yield_resume": [A, RESUME],
        "repeat_wait": [A, Observe("poll", "a", "poll"), RESUME],
        "interleave": [
            A,
            replace(command_case("b", 56, label="docs"), count=30),
            RESUME,
        ],
        "search_interleave": [A, B, RESUME],
        "search_overlap": [
            A,
            replace(CASES["search_parallel"][0], name="b", count=30),
            RESUME,
        ],
        "search_pending": [
            replace(LOOKUP, name="a", count=30),
            replace(COMMAND, name="b", count=30),
            RESUME,
        ],
        "multi_pending": [
            A,
            B,
            replace(CASES["poll"][0], name="c", count=30),
            Observe("resume_b", "b"),
            Observe("resume_c", "c"),
            RESUME,
        ],
        "terminate": [
            Phase(
                "allocate",
                30,
                "globalThis.buf=new Uint8Array(8*1024*1024).fill(1);" + HOLD,
                None,
            ),
            Observe("stop", "allocate", "terminate"),
        ],
    }
)


# Keep accumulator types distinct. Both ordinary sums and half increments are
# exactly representable here. Compute expected results independently of V8.
def arithmetic():
    for millions in (1, 20):
        n = millions * 1_000_000
        total = n * (n - 1) // 2
        for kind, update, value in (
            ("add", "a+=i", total),
            ("int32", "a=(a+i)|0", (total + 2**31) % 2**32 - 2**31),
            ("fraction", "a+=i+0.5", total + n // 2),
        ):
            loop = f"let a=0;for(let i=0;i<{n};i++){{{update};}}"
            for scope, source in (
                ("module", loop + "text(a)"),
                ("function", "function sum(){" + loop + "return a}text(sum())"),
            ):
                yield Phase(f"{scope}_{kind}_{millions}m", 7, source, str(value))


def timer_pairs():
    # A previous success must not hide a missing write on a later trial.
    for i in range(3):
        yield Phase(
            f"throw_{i}",
            1,
            "await new Promise(()=>setTimeout(()=>{Promise.resolve().then(()=>{"
            f'store("k{i}",{i + 1});text("tick");'
            '});throw Error("eval-timer");},0))',
            "tick",
        )
        yield Phase(f"read_{i}", 1, f'text(String(load("k{i}")))', str(i + 1))


CASES.update(
    {
        "arithmetic": list(arithmetic()),
        "timer": list(timer_pairs()),
        "sessions": [Phase("activate", 64, "text(1)", "1")],
        "lifecycle": [
            Phase("initialize", 1, 'store("sentinel",42);text(42)', "42"),
            Phase("burst", 32, 'text(load("sentinel"))', "42"),
            Phase("after_650ms", 32, 'text(load("sentinel"))', "42"),
            Phase("after_32s", 32, 'text(load("sentinel"))', "42"),
        ],
        "overflow": [Phase("busy", 1, HOLD, None), replace(COMMAND, name="overflow")],
        "sustained": [replace(COMMAND, name="sustained", count=30)],
    }
)
