# Code Mode V8 host evaluation

From the repo root on Linux/macOS, use immutable `codex-code-mode-host` binaries, [uv](https://docs.astral.sh/uv/), Python 3.11–3.14. Loopback gRPC with pinned dependencies, [local proto](../../codex-rs/code-mode-protocol/src/grpc/codex.code_mode.v1.proto) and synthetic callbacks. No builds, credentials, history, shell, provider or search ranking.

```sh
bench() { uv run --script evals/v8/run.py --baseline "$old" --candidate "$new" "$@"; }
bench --smoke                           # wiring only
bench --cases mixed_swarm pool_cliff
bench --output comparison.json           # 2 pairs, 2 min/soak (8 min of soak)
bench --resume comparison.json           # after interruption only
bench --full --output full.json          # 4 pairs, 10 min/soak (80 min of soak)
```

Omit `--candidate` for one build. Use `--full` for late peaks and more tail samples. `--pairs N` changes repetitions only (even). Default `results/<timestamp>.json`; no overwrite. Each completed run syncs to `OUTPUT.partial`. Resume with the same machine, options and inputs; only unfinished runs restart. Final JSON replaces the checkpoint.

## [Workloads](workloads.py) and [concurrency](swarm.py)

Vary JS comments. Install 100 tools except arithmetic, timer, sessions, lifecycle and mixed. Reverse batch replies. Sessions are independent unless synchronized.

|Work|Cases|
|---|---|
|100 cells|command/command_tail (3.8/23KB), stdout (6.4KB), poll (731B); parallel (two outputs, 13.5KB), parallel_4, parallel_mixed (+poll); search (8 declarations), search_parallel (+command), search_pair (two queries); tiny, call, tools, loop (1M sum), overflow (one pending)|
|JS variants (100 cells)|command_literal (unquoted keys), command_variable (bind result), command_dynamic (template + spread): same arguments and output as command. command_transform (filter/map stdout); parallel_dynamic (generate parallel_4 via map + allSettled); search_then_call (select and invoke a returned tool)|
|Payloads|30× rows/save/load (25k received/stored/reloaded), text (2M ASCII); 15× input (send rows), control (stringify, send {}); hold 16 pending|
|30 cycles|yield_resume, repeat_wait (poll first), interleave, search_interleave, search_overlap, search_pending, multi_pending (resume BCA), terminate (8MiB, verify gone), sustained (four synchronized sessions)|
|Compute|mixed (51 short, seed, 25 load/stores, 20 sorts, eight pending); arithmetic (7× module/function × 1M/20M × add/int32/fraction); timer (3 throws: error, microtask output, next-cell read)|
|Lifecycle|sessions (RSS/threads after 650ms at 1/8/32/33/64→1→0); lifecycle (32 reads now, after 250/350/650ms and 29/32s idle); agent_churn (10×100 open/check/close)|
|Commands|agent_swarm (8/16/32 sessions ×64); pool_cliff (1/2/3/4/5/8/16/32/64 sessions round-robin ×16); noisy_neighbor (7 lanes/5ms; eighth idle vs 20M sum/25ms)|
|Park serially per session, release together|parked_swarm (16×4 held 650ms); eight waves for resume_storm and cancel_storm (16×4, cancel half in latter) and parallel_cliff (1/2/4/5/8/16 cells in one session, resume + 1M sum)|
|Seeded commands/search/poll/parallel/JSON/compute, two parked, reverse waits|mixed_swarm (16 bursty); long_soak (8 paced every 250ms, 480 actions/lane; full 2400)|
|JS concurrency|agent_swarm_js cycles the six variants; resume_storm_js and cancel_storm_js rotate the four command forms; mixed_swarm_js interleaves search, transformed output and a stored counter. Same lane counts and schedules as their controls, different work; compare builds within each case.|
|Allocation and isolation|gc_cliff (32 cells/input, 1–2048KiB ASCII or 1–32MiB arrays), gc_collision (8 synchronized lanes alternating ASCII/arrays); session_isolation (16 lanes, same keys/tools, distinct values); multi_host (16 sessions across 1/2/4/8 hosts)|
|GC cadence|gc_cadence: 128 tiny cells each on 1/4/5/8/16/32 sessions, round-robin vs parallel rounds|
|Cancellation|cancel_cliff: 64 parked across 64/32/16/8/4 sessions, terminate 0/50/100%, resume rest; rotate targets and release order over eight waves|
|Foreground|cleanup_interference: one foreground session, 24 commands due every 2ms with 16×4 parked; hold through traffic or start resume/cancel/alternating waves at 16ms|
|Recovery|post_cancel_recovery: one command due 0/1/5/25/100/350ms from last of 64 termination replies. Separate trials on a former vs independent session|

## Comparing runs

`early/release/late` group commands by **scheduled** time, including backlog. The console and `foreground_dispatch` count client starts before, during or after release (start inclusive, last reply exclusive). This does not establish overlap with GC or host execution.

- Match machine, power, build, protocol and duration. Fresh hosts, hash-warmed cache, alternating AB/BA.
- **ops/s, wall p50/p95/p99 ms, host CPU ms/op, peak RSS MiB**. Median across runs; nearest-rank tails may equal maxima. CPU tick-limited.
- Rates count cells/cycles/batches/churn sessions/mixed actions including checks and pacing except lifecycle pauses. Contention: include backlog; time from wave release; other latencies omit openers. Timer checks only; sessions memory only.
- Linux VmHWM before teardown. macOS/multi_host: max sampled RSS (sum concurrent samples; shared pages repeat). Raw Linux PSS where available.
- Archive schema 4 JSON with revisions/flags. Timer mismatch exits 1 after saving; other mismatches abort. Compare matching points only.

`summary` holds the six measurements. `details` uses the same workload/build keys and only the existing RPC timings and process samples:

- `mean_ms`: host + RPC remainder + time outside RPC (including backlog). Host time includes callback waits; the remainder is not pure network time. Sum sequential calls for interleaves; no split for churn. Compare first/rest, odd/even or first/overlapping slots. Never subtract percentiles.
- `mean_mib`: open, highest sampled RSS, end and close. Linux anonymous/file/shared components come from the same sample, not VmHWM. Close is a checkpoint, not proof of reclamation.
