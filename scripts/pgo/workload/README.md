# Offline v3 layout workloads

Six scripted workloads supplement the footprint scenarios when training the v3 CLI
function order. All text, files and commands are generated. The workloads use a local
provider and require no sign-in, external network or model calls.

| Workload | What it runs |
| --- | --- |
| `long` | One 16-turn Desktop conversation past 250k tokens: steering, yielded cells, polling, notes and a fresh context window |
| `team` | A root and two waves of two subagents in Code Mode, with follow-ups and the message board, over TLS |
| `multi` | Three conversations at once on one server, with subagents, MCP tool search, an interrupted turn and a second client |
| `store` | Listing, paging, resuming, compacting, forking and unloading saved conversations |
| `fallback` | WebSocket refused: full HTTP requests, server-sent events, one overload, over stdio |
| `exec` | One headless run |

[config.toml](config.toml) enables Code Mode only,
System1, memories, token budget with notes, step model switching and Full Access.

Use the [footprint trainer](../../../evals/footprint/README.md#refresh-v3-layout-and-outlining-protection)
to combine these traces with the footprint cases. To collect just these QEMU traces,
use the same Python environment and run:

```sh
python3 scripts/pgo/workload/run.py --package /path/to/unstripped-v3 \
  --traces /path/to/new-traces
```

The runner uses Bubblewrap with an isolated network, a read-only host and `~/.codex`
hidden. It keeps traces only if all selected cases pass. Omit case names to trace all
six. The traces do not change the compiler's PGO profile.

Validate builds with independent workloads. These cases do not cover signed-in
ChatGPT routes, Apps, Claude Code and Cursor runtimes, web search, extraction of
memories from old sessions or the terminal UI.
