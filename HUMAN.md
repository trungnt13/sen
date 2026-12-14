---
audience: Humans only
instruction: AI AGENTS MUST NOT READ THIS FILE
---

# SEN architecture

## Code Mode: what does `exec` reuse?

Each `exec` runs a JavaScript program called a **cell**. V8 is the engine that runs it.
An **isolate** is an instance of V8 with its own heap. A **context** gives the cell its
own global object and built-ins inside that isolate.

**Figure 1. Before and after the [SEN isolate pool proposal](https://github.com/trungnt13/sen/pull/415).**

```text
Before
Agent A
 ├── exec 1 → new isolate → destroy
 ├── exec 2 → new isolate → destroy
 └── exec 3 → new isolate → destroy

After
Agent A
 └── Private isolate pool
      ├── Isolate A1
      │    ├── exec 1 → fresh context
      │    └── exec 2 → fresh context
      └── Isolate A2
           └── exec 3 → fresh context (concurrent)

Agent B
 └── Private isolate pool
      └── Isolate B1
           └── exec 1 → fresh context
```

**Reuse the engine, not the globals.** Before pooling, Agent A creates three isolates
for three calls. In this example, it needs only two:

- **Sequential calls:** `exec 1` finishes before `exec 2` starts. A1 can prepare a fresh
  context after sending the first result, so the second call skips isolate setup.
- **Overlapping calls:** `exec 3` starts while `exec 2` is still running. It gets A2.
  Each isolate runs one cell at a time on its own thread. If `exec 2` is waiting for
  a tool, a busy loop in `exec 3` cannot keep A1 from processing the reply.
- **Separate agents:** Each Code Mode session owns its pool. Agent B cannot borrow A1,
  even when A1 is idle.

### What survives a call?

Suppose `exec 1` runs `globalThis.count = 1` and `store("count", 1)`. After it finishes,
`exec 2` sees `globalThis.count` as `undefined`, but `load("count")` returns `1`.
The session owns stored values, so this works even if the second call gets a different isolate.

### What does reuse cost?

Keeping isolates ready saves setup time but holds memory between calls. Each session can
reuse up to four workers (threads with their isolates). If all four are busy, extra cells
get one-use workers. Across all sessions, the host keeps at most four idle workers and
retires them after 30 seconds of inactivity.
