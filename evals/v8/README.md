# Code Mode V8 host evaluation

Measure `codex-code-mode-host` over loopback gRPC: JSON and nested tool waits included, not CLI, provider or V8 alone.
Linux/macOS, [uv](https://docs.astral.sh/uv/), Python 3.11–3.14. First run installs pinned dependencies.
Uses the [local proto](../../codex-rs/code-mode-protocol/src/grpc/codex.code_mode.v1.proto); no build, stubs, credentials or second checkout needed.

```sh
# Repository root; immutable native executables
old=/old/bin/codex-code-mode-host
new=/new/bin/codex-code-mode-host
bench() { uv run --script evals/v8/run.py --baseline "$old" --candidate "$new" "$@"; }
bench --smoke
bench --output comparison.json
bench --cases input control
```

Omit `--candidate "$new"` for one build. No overwrites. Default: `evals/v8/results/<timestamp>.json`.
`--smoke`: wiring only, one launch/build/case, shorter phases, no 32s sample.

## Workloads

Start with `command`. Synthetic tools; no shell, session files or simulated delays.
Fresh process/session per case. JS comments vary per cell. First measured cell installs 100 tools; later cells reuse that revision (`mixed`: none).

| Case | Cells | Work |
|---|---:|---|
| `command`, `command_tail` | 100 each | Full `exec_command` result: near median (3.8 KB) or p95 (23 KB) |
| `stdout`, `parallel` | 100 each | Output only (6.4 KB); two calls via `Promise.allSettled` (13.5 KB total) |
| `poll` | 100 | `write_stdin` (751 bytes) |
| `tiny`, `call` | 100 each | Number; local tool ({} → short string) |
| `tools`, `loop` | 100 each | Enumerate bindings; sum 1M integers |
| `rows`, `text` | 30 each | Receive 25k rows; 2M ASCII characters |
| `save`, `load` | 30; 31 | Create/store/reload 25k rows; seed once then reload 30 times |
| `input`, `control` | 15 each | Send 25k rows; stringify same object but send {} (delta includes transport/client) |
| `hold` | 16 | Yield successive cells; never resume |
| `mixed` | 105 | 51 short, seed 510,001 JSON bytes, 25 load/stores, 20 sorts of 50k objects, hold eight |

Bad admissions, outputs, outcomes, arguments, callback counts, RPC errors or timeouts abort the run.

## How to compare

- Match hardware, power, build profile and protocol. Run alone on a quiet host. Full A/B default: four pairs (AB/BA/AB/BA) per case, ≥256s idle. Increase `--pairs` by twos for noise.
- Hash before each launch to warm file cache, not V8. `first_ms`: phase opener, not process startup. Cold cell: `tiny.first_ms`, not `load` or later phases.
- Exclude openers from median `host_ms` (outcome ready), nearest-rank host p95 (possibly maximum) and median `wall_ms` (through RPC delivery). Report cross-process medians. `cpu_ms`: total through last phase including setup.
- `rss_mib`: current at final phase end; `mixed` also samples 0.5s and 32s after close. macOS: current only. Linux: anonymous, file, idle `exec_mib` (file-backed executable subset), pre-close `VmHWM` (`peak_mib`, whole process including startup, not launcher/current samples).
- Time ratio: old/new. RSS change: new/old − 1. Require 2× speed and 30% lower peak **on the same case**. Report cold, tail, compute and idle regressions separately. Never pool unrelated cases or compare machines.
- Archive JSON (machine, binary/script/protocol SHA-256, ordered runs, raw cell ns including setup, memory bytes, summaries) with revisions and build flags. Rerun both builds after timing/workload changes. Rename changed workloads; bump `schema` for incompatible reports.
