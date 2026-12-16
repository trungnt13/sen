"""Synthetic fixtures. Build all payloads before timing the host."""

import json
from collections import namedtuple


def encoded(value):
    return json.dumps(value, separators=(",", ":"), sort_keys=True).encode()


Callback = namedtuple("Callback", "reply arguments name", defaults=[b"{}", "t0"])
# A missing expected result keeps the cell pending.
Phase = namedtuple(
    "Phase", "name count source expected callbacks followup", defaults=[(), ()]
)
Observe = namedtuple("Observe", "name target action", defaults=["wait"])


# 485/448/3796 median source/arguments/result bytes; 23276 p95 result.
# Stdout, paired outputs and polls target 6439, 13504 and 731 visible bytes.
def command(label="core", lines=56, files=19):
    paths = " ".join(f"src/{label}/part{i:02}.rs" for i in range(files))
    args = dict(workdir="/workspace", max_output_tokens=10000, yield_time_ms=1000)
    args["cmd"] = f"rg -n 'fn ' {paths}"
    output = "".join(
        f'src/{label}/part{i:02}.rs:{i + 1}: fn visit() {{ log("sample item {i:04}"); }}\n'
        for i in range(lines)
    )
    result = dict(chunk_id="a1b2c3", exit_code=0, wall_time_seconds=0.125)
    result.update(output=output, original_token_count=len(output) // 4)
    return Callback(encoded(result), encoded(args), "exec_command")


def search(topic, start):
    tools = []
    for i in range(start, start + 8):
        description = (
            f"Look up {topic} records in collection {i}. Return matching entries with "
            "their display names and a cursor for the next page.\n"
            f"type t{i} = (_: {{ query: string, limit?: number, cursor?: string }}) => any;"
        )
        tools.append(dict(name=f"t{i}", description=description))
    args = encoded(dict(query=topic, limit=8))
    return Callback(encoded(dict(tools=tools)), args, "tool_search")


def tool(name, *calls, stdout=False):
    expr = ",".join(f"tools.{c.name}({c.arguments.decode()})" for c in calls)
    if len(calls) == 1:
        js = f"text((await {expr}).output)" if stdout else f"text(await {expr})"
    elif stdout:
        js = f"const results=await Promise.allSettled([{expr}]);for(const r of results)text(r.value.output)"
    else:
        js = f"for(const r of await Promise.all([{expr}]))text(r)"
    outputs = tuple(c.reply.decode() for c in calls)
    if stdout:
        outputs = tuple(json.loads(x)["output"] for x in outputs)
    return Phase(name, 100, js, outputs[0] if len(calls) == 1 else outputs, calls)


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
            suffix = f"{kind}_{millions}m"
            fn = "function sum(){" + loop + "return a}text(sum())"
            yield Phase("module_" + suffix, 7, loop + "text(a)", str(value))
            yield Phase("function_" + suffix, 7, fn, str(value))


timer = []
for i in range(3):
    js = (
        "await new Promise(()=>setTimeout(()=>{Promise.resolve().then(()=>{"
        f'store("k{i}",{i + 1});text("tick");'
        '});throw Error("eval-timer");},0))'
    )
    timer.append(Phase(f"throw_{i}", 1, js, "tick"))
    timer.append(Phase(f"read_{i}", 1, f'text(String(load("k{i}")))', str(i + 1)))

cmd, lookup = command(), search("calendar", 10)
pair = command("left", 107, 14), command("main", 107, 14)
reason = "Wait for the build to finish and inspect the exit code."
poll_args = dict(session_id=12345, chars="", yield_time_ms=1000, reason=reason)
poll = Callback(command(lines=10).reply, encoded(poll_args), "write_stdin")
rows = 'Array.from({length:25000},(_,i)=>({file:"abc.txt",line:i,matches:["foo","bar","baz"]}))'
row = dict(file="abc.txt", matches=["foo", "bar", "baz"])
payload = encoded([dict(row, line=i) for i in range(25000)])
read = 'text([r.length,r[24999].line,r[0].matches[2]].join(":"))'
load = 'const r=load("rows");' + read
save = f'store("rows",{rows});'
result = "25000:24999:baz"
receive = "const r=await tools.t0({});" + read
outbound = Callback(b'"abc"', b'{"rows":' + payload + b"}")
ascii_text = Callback(encoded(("a" * 79 + "\n") * 25000))
inspect_text = 'const s=await tools.t0({});text([s.length,s.charCodeAt(0),s.charCodeAt(s.length-1)].join(":"))'
call = "text(await tools.t0({}))"
control = f'const rows={rows};if(JSON.stringify({{rows}}).length!==1538900)throw Error("size");'
send = f"const rows={rows};text(await tools.t0({{rows}}))"
abc = Callback(b'"abc"')
hold = "yield_control();await new Promise(()=>{})"
seed = 'const x=Array.from({length:5000},(_,i)=>({id:String(i).padStart(4,"0"),s:"a".repeat(81)}));store("rows",x);text(JSON.stringify(x).length)'
copy = 'const x=load("rows");store("rows",x);text(x.length+":"+x[4999].id)'
sort = 'const a=Array.from({length:50000},(_,i)=>({id:i,k:(i*16807)%50000}));a.sort((a,b)=>a.k-b.k);text([a[0].k,a[27182].k,a[49999].k].join(":"))'
loop = "let s=0;for(let i=0;i<1000000;i++)s+=i;text(s)"

COMMAND, LOOKUP = tool("command", cmd), tool("search", lookup)


def via_variable(cb):
    return f"const result=await tools.{cb.name}({cb.arguments.decode()});text(result)"


def command_shapes(cb):
    # The first three keep the same arguments, reply and visible text as command.
    args = json.loads(cb.arguments)
    literal = ",".join(f"{k}:{json.dumps(v)}" for k, v in args.items())
    program, rest = args.pop("cmd").split(" ", 1)
    direct = f"tools.exec_command({{{literal}}})"
    dynamic = (
        f"const opts={encoded(args).decode()},bin={json.dumps(program)},args={json.dumps(rest)};"
        "text(await tools.exec_command({cmd:`${bin} ${args}`,...opts}))"
    )
    transform = (
        "const run=args=>tools.exec_command(args);"
        f"const {{output}}=await run({{{literal}}});"
        r'text(output.split("\n").filter((_,i)=>i%2===0).map(s=>s.split(":")[0]).slice(0,8).join("\n"))'
    )
    lines = json.loads(cb.reply)["output"].splitlines()
    paths = [line.partition(":")[0] for line in lines[:16:2]]
    base = tool("command_literal", cb)
    return (
        base._replace(source=f"text(await {direct})"),
        base._replace(name="command_variable", source=via_variable(cb)),
        base._replace(name="command_dynamic", source=dynamic),
        base._replace(
            name="command_transform", source=transform, expected="\n".join(paths)
        ),
    )


parallel4 = tool("parallel_4", *pair, command("data", 56, 14), command("docs", 56, 14))
parallel_dynamic = parallel4._replace(
    name="parallel_dynamic",
    source=f"const base={pair[0].arguments.decode()};"
    'const jobs=["left","main","data","docs"].map(dir=>tools.exec_command({'
    '...base,cmd:base.cmd.replaceAll("/left/","/"+dir+"/")}));'
    "const results=await Promise.allSettled(jobs);"
    "for(const r of results)text(r.value)",
)
discovery = search("calendar", 0)
search_then_call = Phase(
    "search_then_call",
    100,
    f"const found=await tools.tool_search({discovery.arguments.decode()});"
    'const match=found.tools.find(t=>t.description.includes("collection 0."));'
    'const events=await tools[match.name]({query:"review",limit:1});text(events[0])',
    "meeting",
    (discovery,),
    (Callback(b'["meeting"]', b'{"query":"review","limit":1}'),),
)
JS_TOOLS = (*command_shapes(cmd), parallel_dynamic, search_then_call)
single = [
    COMMAND,
    tool("command_tail", command(lines=343)),
    tool("stdout", command(lines=102), stdout=True),
    tool("parallel", *pair, stdout=True),
    tool("poll", poll),
    parallel4,
    tool("parallel_mixed", cmd, poll),
    LOOKUP,
    tool("search_parallel", lookup, cmd),
    tool("search_pair", lookup, search("contacts", 20)),
    Phase("tiny", 100, "text(42)", "42"),
    Phase("call", 100, call, "abc", (abc,)),
    Phase("rows", 30, receive, result, (Callback(payload),)),
    Phase("save", 30, save + load, result),
    Phase("text", 30, inspect_text, "2000000:97:10", (ascii_text,)),
    Phase("load", 30, load, result),
    Phase("tools", 100, "text(Object.keys(tools).length)", "100"),
    Phase("loop", 100, loop, "499999500000"),
    Phase("hold", 16, hold, None),
    Phase("control", 15, control + call, "abc", (abc,)),
    Phase("input", 15, send, "abc", (outbound,)),
    *JS_TOOLS,
]
CASES = {p.name: [p] for p in single}
CASES["load"].insert(0, Phase("prime", 1, save + 'text("ok")', "ok"))


# Observe targets stay pending across the other steps in the cycle.
def step(name, phase):
    return phase._replace(name=name, count=30)


a = step("a", tool("command", command("util")))
b, c = step("b", LOOKUP), step("c", CASES["poll"][0])
resume = Observe("resume", "a")
buffer = "globalThis.buf=new Uint8Array(8*1024*1024).fill(1);" + hold
allocate = Phase("allocate", 30, buffer, None)
pauses = {
    "after_250ms": 0.25,
    "after_350ms": 0.35,
    "after_650ms": 0.65,
    "after_29s": 29,
    "after_32s": 32,
}
CASES.update(
    mixed=[
        Phase("short", 51, 'text("ok")', "ok"),
        Phase("seed", 1, seed, "510001"),
        Phase("loadstore", 25, copy, "5000:4999"),
        Phase("sort", 20, sort, "0:27182:49999"),
        Phase("held", 8, hold, None),
    ],
    yield_resume=[a, resume],
    repeat_wait=[a, Observe("poll", "a", "poll"), resume],
    interleave=[a, step("b", tool("command", command("docs"))), resume],
    search_interleave=[a, b, resume],
    search_overlap=[a, step("b", CASES["search_parallel"][0]), resume],
    search_pending=[step("a", LOOKUP), step("b", COMMAND), resume],
    multi_pending=[a, b, c, Observe("resume_b", "b"), Observe("resume_c", "c"), resume],
    terminate=[allocate, Observe("stop", "allocate", "terminate")],
    arithmetic=list(arithmetic()),
    timer=timer,
    sessions=[Phase("activate", 64, "text(1)", "1")],
    lifecycle=[
        Phase("initialize", 1, 'store("sentinel",42);text(42)', "42"),
        *(Phase(k, 32, 'text(load("sentinel"))', "42") for k in ("burst", *pauses)),
    ],
    overflow=[Phase("busy", 1, hold, None), COMMAND._replace(name="overflow")],
    sustained=[step("sustained", COMMAND)],
)
