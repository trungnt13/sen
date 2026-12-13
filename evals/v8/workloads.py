"""Fixed Code Mode workloads. Generate tool fixtures outside the timing window."""

import json
from dataclasses import dataclass


@dataclass(frozen=True)
class Phase:
    name: str
    count: int
    source: str
    expected: str | None  # None means yield and keep the cell alive.
    reply: bytes | None = None
    arguments: bytes = b"{}"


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

# Each case has a new process. Only phases within a case share a session.
CASES = {
    "tiny": [Phase("tiny", 100, "text(42)", "42")],
    "call": [Phase("call", 100, CALL, "abc", b'"abc"')],
    "rows": [
        Phase(
            "rows",
            30,
            'const r=await tools.t0({});text([r.length,r[24999].line,r[0].matches[2]].join(":"))',
            "25000:24999:baz",
            ROW_JSON,
        )
    ],
    "save": [Phase("save", 30, f'store("rows",{ROWS});' + LOAD, "25000:24999:baz")],
    "text": [
        Phase(
            "text",
            30,
            'const s=await tools.t0({});text([s.length,s.charCodeAt(0),s.charCodeAt(s.length-1)].join(":"))',
            "2000000:97:10",
            json.dumps(("a" * 79 + "\n") * 25000).encode(),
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
            b'"abc"',
        )
    ],
    "input": [
        Phase(
            "input",
            15,
            f"const rows={ROWS};text(await tools.t0({{rows}}))",
            "abc",
            b'"abc"',
            INPUT,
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
