# SEN footprint

Run on Linux with Python 3.11+ and two **trusted** package directories (each
with `bin/codex`, `bin/codex-exec-server`, `bin/codex-code-mode-host` and its
sidecars). For an A/A control, pass the same directory twice:

```sh
python3 evals/footprint/run.py --baseline /path/to/installed \
  --candidate /path/to/candidate --output /path/to/comparison.json
```

For two standalone app-server packages, the runner uses `bin/codex-app-server`
instead of `bin/codex` and runs app-idle, turns, children and history. The same
package selection works for training: use a separate output directory for the
standalone server’s order.

Five pairs per scenario by default, alternating AB/BA. The scenarios cover
app-server idle, 12 Code Mode tool turns, a parent and two child threads,
four synthetic long histories (loaded, idle, unloaded, resumed), TUI idle and
reply, one `codex exec` turn, and the standalone executor's read and process
RPCs. `--runs 1 --history-idle 2` is only a wiring smoke check.

Both arms are copied to private inodes, synced and evicted with
`POSIX_FADV_DONTNEED` (equivalent to `sync FILE; dd if=FILE iflag=nocache count=0`),
then run once per scenario unmeasured. This avoids inflating RSS with freshly
written page-cache folios. Sessions and credentials are not reused: children
have a fresh `HOME` and `CODEX_HOME`, and Responses uses a synthetic loopback
provider with no authorization header.

The table and JSON report KiB, p50 and nearest-rank p95 in ms, with raw samples
and per-run loads in JSON. High RSS is the greater of the main process's
high-water mark at the last sample and the largest sampled process-tree RSS.
It misses short children and later peaks: `exec` is sampled only while it waits
for the model. Compare swap as well as RSS. Judge latency on a quiet
host with a same-method A/A control, not a single pair.

## Refresh v3 layout and outlining protection

Refresh the lists when fewer than 99% of Rust names match in the build log,
after V8 or compiler updates, or after large code changes. Also check for
**missing** functions: even a 100% match says nothing about code the old list
never contained. New lists invalidate the v3 build cache.

Start with the unpacked package of a release build with `SEN_V3_STRIP=none`, which
keeps the symbols. For the CLI package, have `llvm-nm`, `qemu-x86_64`, `bwrap`,
`openssl` and `uv` on `PATH`, and cache the locked `evals/v8` dependencies for
offline operation. Prepare a Python 3.11+ environment for the scripted workload:

```sh
uv venv ~/.cache/sen-layout-venv --python 3.11
uv pip install --python ~/.cache/sen-layout-venv/bin/python \
  aiohttp==3.14.3 zstandard==0.26.0
~/.cache/sen-layout-venv/bin/python evals/footprint/train.py \
  --package /path/to/unstripped-v3 \
  --cli-order /path/to/target/codex-v3.order \
  --output /path/to/new-orders
```

Use the uncompressed order the linker resolved for this exact CLI build
(`$CARGO_TARGET_DIR/codex-v3.order`), not the compressed pinned names.
With `--cli-order`, the report counts orderable function addresses and those
missing from the list, per case and across all traces. A match on any alias
covers that address. `unlisted_pcs` counts QEMU translation records in those
missing functions, out of `orderable_pcs`. Repeated traces add records, but
only vote once per scenario. `unlisted_function_bytes` sums function or fragment
sizes, not executed bytes, page residency or execution frequency. Compare
like cases between releases. Investigate rising gaps even with a high build
match rate. Omit the option for a first build without an order.

The trainer uses QEMU translation coverage, not timings. The CLI orders cases
as app idle, short turns, [team](../../scripts/pgo/workload/run.py), children,
TUI idle, short headless exec, history and [sampling](sampling.py). Team runs two waves of
agents, follows up with a worker, resets context after writing a note, reads,
resumes and forks history, then runs concurrent threads with MCP. Sampling
warms a single thread, then sends a long prefix and streams 20 consecutive
Code Mode shell calls in four-character chunks. Each result must continue
the preceding response and carry the expected shell marker. Sampling
responses include token usage. Each case contributes its
largest QEMU trace. Neither case is an independent performance holdout.
The executor gets separate idle and request traces, and the Code Mode
host runs the `evals/v8/run.py --smoke` cases.

For the fourth list, repeat training with `--package` pointing to the unpacked
standalone server package (with `bin/codex-app-server`) and a separate output
directory. This run needs only QEMU, `llvm-nm` and the footprint scenarios.
It uses QEMU `-0 sen` to avoid re-exec and records app idle, turns, children
and history in that order.

To adopt the lists, write each with `gzip -9n` to
`scripts/pgo/<binary>-v3.order.gz`, rebuild, and compare the new package with
the previous one here, including workloads the training did not cover. New lists
can change which functions LLVM outlines. Check the rebuilt CLI again, and
append missing names without reordering the protected prefix. A new trace
can miss paths covered by an earlier release. Check for lost coverage before
replacing the list. For existing QEMU traces,
use `scripts/pgo/v3_layout.py ELF OUTPUT CASE=TRACE ... --bound-order /path/to/codex-v3.order` directly.

### Refresh CLI and executor blocks

After a Rust or LLVM update, first build with `SEN_V3_STRIP=none` and
`SEN_V3_TRAIN_BLOCKS=1` in a fresh output directory without a shared cache.
This emits unsplit CLI and executor binaries with basic-block address maps.
Use the same Rust toolchain's `llvm-readobj` and QEMU with raw `OBJD-T` output:

```sh
python3 evals/footprint/train.py --package /path/to/unsplit-v3 \
  --blocks /path/to/llvm-readobj --output /tmp/v3-blocks
for bin in codex codex-exec-server; do
  gzip -9nc "/tmp/v3-blocks/$bin.blocks" > "scripts/pgo/$bin-v3.blocks.gz"
done
```

Block training uses only the footprint scenarios, not the scripted workload.
Unset `SEN_V3_TRAIN_BLOCKS`, rebuild with symbols, then refresh the function
orders above. The second pass places the split fragments used by each binary.
Compare the stripped package against the baseline. Do not ship the training build.
