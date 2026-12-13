# Code Mode V8 host evaluation

Loopback gRPC to `codex-code-mode-host`: JSON and callbacks, not CLI/provider or V8 alone.
Linux/macOS, [uv](https://docs.astral.sh/uv/), Python 3.11–3.14. First run installs pinned deps. Uses [local proto](../../codex-rs/code-mode-protocol/src/grpc/codex.code_mode.v1.proto); no build, stubs, credentials or second checkout.

```sh
# Repo root; immutable native binaries
bench() { uv run --script evals/v8/run.py --baseline "$old" --candidate "$new" "$@"; }
bench --smoke
bench --output comparison.json
bench --cases search search_parallel search_interleave
```

Set `old`, `new` to host paths; drop `--candidate "$new"` for one. No overwrites; default `results/<timestamp>.json` here.
`--smoke`: wiring only, one launch/build/case, shorter phases, no 32s sample.

## Workloads

Start with `command`. Synthetic callbacks; no shell, ranking, session data or fake delays. Fresh process/session per case; vary JS comments. First measured cell installs 100 tools; reuse revision (`mixed`: none). RPC, timeout, identity, argument, count or output errors abort.

| Cells each | Cases |
|---:|---|
|100|`command`, `command_tail`: full `exec_command` reply near median/p95 (3.8/23 KB); `stdout`: output only (6.4 KB); `poll`: `write_stdin` (751 B)|
|100|`parallel`: two outputs via allSettled (13.5 KB); `parallel_4`: four commands; `parallel_mixed`: command + poll|
|100|`search`: `tool_search`, eight declarations; `search_parallel`: + command; `search_pair`: two queries. Reverse parallel replies.|
|100|`tiny`: number; `call`: {} → short string; `tools`: enumerate; `loop`: sum 1M integers|
|30|`rows`: receive 25k rows; `text`: 2M ASCII; `save`: create/store/reload rows; `load`: seed once + 30 reloads|
|15|`input`: send rows; `control`: stringify same object, send {} (delta includes transport/client)|
|16|`hold`: yield; never resume|
|105|`mixed`: 51 short, seed 510001 JSON bytes, 25 load/stores, 20 sorts of 50k objects, hold eight|

30 cycles each. `yield_resume`: command yields, Wait releases reply. `repeat_wait`: zero-ms Wait first.
`interleave`: run another command between; `search_interleave`: search instead; `search_overlap`: both concurrently; `search_pending`: search yields, run command.
`multi_pending`: yield command/search/poll, resume BCA. `terminate`: touch 8 MiB, yield, terminate; verify missing cell; RSS again 0.5s later.

## How to compare

- Match quiet machine, power, build profile and protocol. Default AB/BA/AB/BA per case (≥260s idle); increase `--pairs` by twos.
- Each launch hashes to warm file cache. `first_ms`: step opener, not startup (cold: `tiny.first_ms`, not `load`). Exclude openers from median `host_ms` (outcome ready), nearest-rank host p95 (possibly max), median RPC `wall_ms` and `cycle_wall_ms` including checks. Take cross-process medians. `cpu_ms` totals include setup.
- `rss_mib` at final step; `mixed` also 0.5/32s after close. macOS current only. Linux: anonymous, file, idle `exec_mib` (file-backed code), pre-close VmHWM `peak_mib` (whole process including startup, never launcher/current).
- Require 2× speed (old/new) and −30% peak (new/old − 1) together per case. Separate cold, tail, compute and idle regressions. Never pool cases.
- Archive JSON (machine, binary/script/proto SHA-256, ordered raw ns including setup, memory bytes, summaries) with revisions/flags. Rerun both after timing or workload changes. Rename changed cases; bump schema for incompatible reports.
