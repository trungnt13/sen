# Code Mode V8 host evaluation

Loopback gRPC; synthetic tools, no shell/provider/ranking.
Linux/macOS, [uv](https://docs.astral.sh/uv/), Python 3.11–3.14. Pinned deps, [local proto](../../codex-rs/code-mode-protocol/src/grpc/codex.code_mode.v1.proto). No build/credentials/logs.

```sh
# Repo root; immutable codex-code-mode-host paths
bench() { uv run --script evals/v8/run.py --baseline "$old" --candidate "$new" "$@"; }
bench --smoke
bench --cases mixed_swarm pool_cliff
bench --output comparison.json
bench --resume comparison.json  # only after interruption
bench --full --output full.json
```

Default: **2 pairs, 2 min per soak** (8 min of soak). `--full`: 4 pairs, 10 min each (80 min of soak).
Use full for late peaks and more tail samples. `--pairs N` changes repetitions only (even); `--smoke` checks wiring. Omit `--candidate` for one build.

Default output: `results/<timestamp>.json`; no overwrite. Each completed run syncs to `OUTPUT.partial`.
Resume on the same machine with matching options and binaries; replace `--output` with `--resume`. Only unfinished runs restart. Final JSON replaces the checkpoint.

## [Contention](swarm.py)

Synthetic sessions, independent unless synchronized.

|Case|Work|
|---|---|
|agent_swarm|8/16/32 sessions × 64 commands|
|pool_cliff|1/2/3/4/5/8/16/32/64 sessions round-robin ×16|
|parallel_cliff|1/2/4/5/8/16 cells/session, resume + 1M sum|
|noisy_neighbor|7 lanes/5ms; eighth idle vs 20M sum/25ms|
|parked_swarm|16×4 cells held 650ms|
|resume_storm, cancel_storm|16×4 released together; cancel half in latter|
|agent_churn|10×100 open/check/close|
|session_isolation|16 lanes, same keys/tools, distinct values|
|mixed_swarm, long_soak|16 bursty vs 8 paced every 250ms (480 actions/lane; full 2400). Seeded commands/search/poll/parallel/JSON/compute, two parked, reverse waits|
|gc_cliff, gc_collision|32 cells/size vs 8 synchronized lanes alternating ASCII/arrays. Input sizes, not heap|
|multi_host|16 sessions across 1/2/4/8 hosts|

Storms and parallel_cliff: eight waves; park serially/session, release together.

## [Other fixtures](workloads.py)

Vary JS comments. Install 100 tools except arithmetic, timer, sessions, lifecycle and mixed.

|Count|Cases|
|---:|---|
|100|command/command_tail (3.8/23KB), stdout (6.4KB), poll (731B)|
|100|parallel (two outputs, 13.5KB), parallel_4, parallel_mixed (+poll)|
|100|search (8 declarations), search_parallel (+command), search_pair (two queries); reverse replies|
|100|tiny, call, tools, loop (1M sum), overflow (one pending)|
|30|rows/save/load (25k received/stored/reloaded), text (2M ASCII), sustained (four synchronized sessions)|
|15|input (send rows), control (stringify, send {})|
|16|hold pending|
|105|mixed: 51 short, seed, 25 load/stores, 20 sorts, eight pending|
|7|arithmetic: module/function × 1M/20M × add/int32/fraction|
|3|timer throws: check error, microtask output, next-cell read|
|64|sessions: RSS/threads after 650ms at 1/8/32/33/64→1→0|
|32|lifecycle reads now, after 650ms/32s idle|

30 cycles: yield_resume, repeat_wait (poll first), interleave, search_interleave, search_overlap, search_pending, multi_pending (resume BCA), terminate (8MiB, verify gone).

## How to compare

- Match machine/power/build/protocol and duration. Fresh hosts, hash-warmed cache, alternating AB/BA.
- **ops/s, wall p50/p95/p99 ms, host CPU ms/op, peak RSS MiB**. Median across runs; nearest-rank tails may equal maxima. CPU tick-limited.
- Rates count cells/cycles/batches/churn sessions/mixed actions including checks and pacing except lifecycle pauses. Contention: include backlog; time from wave release; other latencies omit openers. Timer checks only; sessions memory only.
- Linux VmHWM before teardown. macOS/multi_host: max sampled RSS (sum concurrent samples; shared pages repeat). Raw Linux PSS where available.
- Archive v3 JSON with revisions/flags. Timer mismatch exits 1 after saving; other mismatches abort. Compare matching points only.
