# Offline PGO workload

Runs the v3 CLI through six scripted workloads shaped like real SEN use. It needs no
sign-in, network or model. Conversation shapes come from aggregate counts of saved
sessions. All text, files and commands are generated. No session content is included.

| Workload | Share | What it runs |
| --- | ---: | --- |
| `long` | 31% | One 16-turn Desktop conversation past 250k tokens: steering, yielded cells, polling, notes and a fresh context window |
| `team` | 30% | A root and two waves of two subagents in Code Mode, with follow-ups and the message board, over TLS |
| `multi` | 19% | Three conversations at once on one server, with subagents, MCP tool search, an interrupted turn and a second client |
| `store` | 9% | Listing, paging, resuming, compacting, forking and unloading saved conversations |
| `fallback` | 7% | WebSocket refused: full HTTP requests, server-sent events, one overload, over stdio |
| `exec` | 4% | One headless run |

[config.toml](config.toml) follows SEN defaults plus the owner's settings: Code Mode only,
System1, memories, token budget with notes, step model switching and Full Access.

    uv venv ~/.cache/pgo-venv && uv pip install --python ~/.cache/pgo-venv aiohttp==3.14.3 zstandard==0.26.0
    ~/.cache/pgo-venv/bin/python run.py --package INSTRUMENTED_PACKAGE --profiles RAW
    python3 merge.py --profdata LLVM_PROFDATA RAW OUTPUT.profdata

Without --profiles, run.py only checks that a normal package completes every workload.
It runs under bwrap without a network, with the host read-only and ~/.codex hidden. It
writes counters only if every workload passes.

merge.py weights each workload to its share, because raw counts measure repetition, not
importance. It fails if one function has more than 8% of all counts.

Not covered: signed-in ChatGPT routes, Apps, Claude Code and Cursor runtimes, web search,
extraction of memories from old sessions, and the terminal UI. Never compare builds with
these workloads. Use different ones, such as [the footprint scenarios](../../../evals/footprint/README.md).
