# Code Mode V8 host evaluation

Loopback gRPC, synthetic tools. No CLI/provider, shell or ranking.
Linux/macOS, [uv](https://docs.astral.sh/uv/), Python 3.11–3.14. Auto-installs pinned deps. [Local proto](../../codex-rs/code-mode-protocol/src/grpc/codex.code_mode.v1.proto); no build, stubs, credentials or logs.

```sh
# Repo root; old/new = immutable native codex-code-mode-host paths
bench() { uv run --script evals/v8/run.py --baseline "$old" --candidate "$new" "$@"; }
bench --smoke
bench --output comparison.json
bench --cases arithmetic timer
```

Single: omit `--candidate`. No overwrites; default `results/<timestamp>.json`.
`--smoke`: wiring only, one short launch/build/case, no 32s waits.

## Workloads

Fresh host/case; vary JS comments. First measured cell sets 100 tools except mixed and first four below.

- `arithmetic`: 7 cells per module/function × 1M/20M × add/int32/fractional sum.
- `timer`: 3 throws: verify error, microtask output and next-cell load. Mismatch exits 1 **after saving**; other mismatches/RPC errors abort.
- `sessions`: RSS/threads 650ms after scaling 1/8/32/33/64 → 1 → 0.
- `lifecycle`: seed; 32 reads now, after 650ms, after 32s idle.
- `overflow`: 100 commands with a pending cell. `sustained`: 30 four-session batches; synchronize replies.

|Cells each|Cases|
|---:|---|
|100|Start: `command`, `command_tail`: exec_command median/p95 (3.8/23 KB); `stdout`: output only (6.4 KB); `poll`: write_stdin (751 B)|
|100|`parallel`: two allSettled outputs (13.5 KB); `parallel_4`: 4 commands; `parallel_mixed`: command + poll|
|100|`search`: tool_search, 8 declarations; `search_parallel`: + command; `search_pair`: two queries. Reverse replies.|
|100|`tiny`: number; `call`: {} → string; `tools`: enumerate; `loop`: sum 1M integers|
|30|`rows`: receive 25k rows; `text`: 2M ASCII; `save`: create/store/reload rows; `load`: seed + 30 reloads|
|15|`input`: send rows; `control`: stringify same, send {} (delta includes transport/client)|
|16|`hold`: yield; never resume|
|105|`mixed`: 51 short, seed 510001 JSON bytes, 25 load/stores, 20 sorts of 50k objects, hold eight|

30 cycles: `yield_resume`: command yields, Wait releases reply. `repeat_wait`: 0ms Wait first.
`interleave`: run command between; `search_interleave`: search instead; `search_overlap`: both parallel; `search_pending`: search yields, run command.
`multi_pending`: yield command/search/poll, resume BCA. `terminate`: touch 8 MiB, yield, stop; verify gone; RSS after 0.5s.

## How to compare

- Match quiet machine, power, build profile and protocol. AB/BA/AB/BA per case (≥557s idle); raise `--pairs` by twos.
- Hashing warms file cache. Exclude step opener (`first_ms`, not startup; cold: tiny, not load) from median host (outcome ready), nearest-rank host p95 (possibly max), median `wall_ms` (RPC) and `cycle_wall_ms` including checks. Take medians across runs. CPU totals include setup.
- RSS at final step; mixed also 0.5/32s after close. macOS current only. Linux: anonymous, file, idle executable subset, pre-close VmHWM (whole process including startup, not launcher/current).
- Target 2× speed (old/new) and −30% peak (new/old − 1) per case. Separate cold, tail, compute and idle regressions. Never pool cases.
- Archive v2 JSON (machine, binary/script/proto SHA-256, ordered raw ns including setup, memory bytes, summaries) with revisions/flags. Rerun both after timing/workload changes. New work: new name. Incompatible JSON: bump schema.
