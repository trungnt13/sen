# Code Mode V8 host evaluation

Compare two **codex-code-mode-host** executables on the same machine. This
measures the real host over loopback gRPC, including its JSON bridge and nested
tool waits. It does not measure a provider, the rest of the CLI, or V8 alone.

Use Linux or macOS, [uv](https://docs.astral.sh/uv/) and Python 3.11–3.14.
The first run installs the pinned script dependencies. The client loads the
[checkout's protocol](../../codex-rs/code-mode-protocol/src/grpc/codex.code_mode.v1.proto)
at startup. No Rust build, pre-generated stubs, credentials or other checkout is
required.

```sh
# From the repository root. Supply immutable, native host executables.
old=/path/to/reference/bin/codex-code-mode-host
new=/path/to/candidate/bin/codex-code-mode-host

uv run --script evals/v8/run.py --baseline "$old" --candidate "$new" --smoke
uv run --script evals/v8/run.py --baseline "$old" --candidate "$new" --output comparison.json

# Isolate one direction of the JSON bridge and its control.
uv run --script evals/v8/run.py --baseline "$old" --candidate "$new" --cases input control
```

Omit `--candidate` for one build. The default output is a new timestamped JSON
file under `evals/v8/results/`. The runner refuses to replace a report.
`--smoke` checks the wiring with one launch per host per case, shorter phases
and no 32-second observation. **Do not use smoke results for comparisons.**

## Workloads

Each case starts a fresh process and session. Except in `mixed`, the first
measured cell installs 100 tools. Later cells refer to the same catalog revision.
The source gets a different trailing comment per execution.

| Case | Cells per process | Work |
| --- | ---: | --- |
| `tiny` | 100 | Return a number. |
| `call` | 100 | Call a local tool with an empty object and receive a short string. |
| `tools` | 100 | Enumerate the tool bindings. |
| `loop` | 100 | Sum a million integers. |
| `rows`, `text` | 30 each | Receive 25,000 structured rows or 2,000,000 ASCII characters. |
| `save` | 30 | Create, store and reload 25,000 rows. |
| `load` | 31 | Seed 25,000 rows in one cell and reload them in 30 later cells. |
| `input`, `control` | 15 each | Send 25,000 rows as tool arguments, or stringify the same object and send an empty object. |
| `hold` | 16 | Yield distinct cells in sequence without resuming them. |
| `mixed` | 105 | Run 51 short cells, seed 510,001 bytes of JSON, load and store it 25 times, sort 50,000 objects 20 times, then hold eight cells. |

The runner checks admissions, outcomes, content, tool arguments and callback
counts. A wrong result, RPC failure or timeout aborts the run. The input/control
difference includes transport and client overhead, not just serialization.

## How to compare

- Use the same hardware, power settings, build profile and protocol. Keep the
  machine quiet. Run one evaluation at a time. The default four pairs run in
  AB, BA, AB, BA order **per case**. Increase `--pairs` by even increments for
  noisy results. The full A/B run spends at least 256 seconds in idle waits.
- The runner reads and hashes the executable before every launch. This warms
  the file cache, not the V8 isolate. `first_ms` is the first execution of a
  phase, not process startup. For a fresh cell use `tiny.first_ms`, not `load`
  or a later `mixed` phase.
- For each phase, exclude its first cell from the median host time (`host_ms`),
  nearest-rank host p95 and median client RPC time (`wall_ms`). Report the
  median of each statistic across processes. Setup cells remain in the raw
  records. A short phase's p95 can be its maximum. Host timing ends at outcome
  readiness; wall timing includes delivery. `cpu_ms` is total host CPU through
  the last phase, including setup, not per-cell latency.
- `rss_mib` is current host RSS at the final phase boundary. Linux also reports
  pre-close `VmHWM` (`peak_mib`, includes startup), anonymous and file RSS.
  Never substitute launcher high-water memory or a current sample for a peak.
  After `mixed` closes the session, sample live RSS at 0.5 and 32 seconds.
  Linux `exec_mib` counts resident file-backed executable mappings, not an
  additional allocation. macOS reports current RSS only.
- Timing ratios are baseline / candidate; memory changes are candidate /
  baseline minus one. For a **2× faster, 30% lower peak RSS** claim, require
  both on the same case. The peak for `mixed` covers the whole session, not a
  single phase. Report cold, tail, compute and idle regressions separately.
  Do not average unrelated workloads or compare across machines.
- Archive the JSON with the source revisions and build flags. It records
  executable, script and protocol SHA-256 hashes, machine metadata, ordered
  runs, per-cell nanoseconds, memory snapshots in bytes and summaries.
  Re-run both binaries with the same suite after any workload or timing change.
  Keep case names stable; use a new name for different work and bump `schema`
  for incompatible report changes.
