# Linux release builds

## Release PGO

Profile-guided optimization (PGO) uses execution data to guide the compiler.
LTO means link-time optimization.

| Build | CPU | LTO | Codegen units | PGO |
| --- | --- | --- | --- | --- |
| Linux CI | Portable x86-64 musl | Thin | 4 | Yes |
| Linux local | x86-64-v3 musl | Fat | 1 | Yes |
| macOS CI | Apple Silicon | Upstream | Upstream | No |

Leave Cargo profiles unchanged. Use one Cargo job for Linux CI. Local v3
uses four jobs but runs Fat LTO for only one executable at a time. Build
Bubblewrap separately without PGO. CI does not need training credentials or
histories. Publish the indexed profile as a dependency, not as a CLI release.

[`setup.py`](../../../../scripts/pgo/setup.py) fetches the musl profile pinned
in `agent-linux-musl.json`. Use Python 3.11+ and
`llvm-tools-preview` from the consuming compiler. Fail if the selected profile
is missing or incompatible. Training versions record provenance; they do not
gate reuse. Keep compiler matching logs and verify the package and real-provider
behavior. Recheck after compiler or source changes. Refresh the profile if
matching or performance declines. A readable profile does not prove a speedup.

For local use, run from `codex-rs`. Omit `--env-file` to validate only:

```bash
pgo_dir=$(mktemp -d)
python3 ../scripts/pgo/setup.py --target x86_64-unknown-linux-musl \
  --output "$pgo_dir" --env-file "$pgo_dir/cargo.env" &&
  while IFS= read -r setting; do export "$setting"; done < "$pgo_dir/cargo.env"
```

Load assignments without evaluating shell code. Pass the same target to Cargo.
Keep the profile until the build ends.

## Linux v3 package

Pin one release version and immutable candidate commit before either build
starts. Use the same candidate for local v3 and GitHub Actions. Start v3 as soon
as its local prerequisites pass. Do not wait for CI dispatch, a runner, a tag
from CI, or a CI result. Start CI after its own checks. Do not wait for the v3
build or a skip decision. If v3 is blocked, report the blocker and ask the owner
whether to skip v3 for this release. Keep CI running.

In a clean task checkout of current `origin/main`, run the pin command. It
selects the version and commits only the workspace version files. Record the
full commit SHA and tag that it prints. Use that checkout for v3; do not build
from unpinned `main` or create a separate version for v3.

```bash
fork_repo=$(gh api repositories/1311776648 --jq .full_name)
GITHUB_REPOSITORY="$fork_repo" python3 .github/scripts/prepare-fork-release.py pin
git tag "$tag" "$sha"  # Local only; use a task-owned checkout.
```

Start the local build using the recipe below. To hand the same commit to the
standard workflow, push it without tags:

```bash
git push --no-follow-tags origin "$sha:refs/heads/agent/pin-release-$sha"
```

After the workflow records `agent/release-<run-id>` at the pinned SHA, the
transport branch is no longer needed. Never replace an existing pin or tag.

On the Ubuntu build host, check full v3 support with the glibc loader. Do not infer support
from AVX2 alone. Build in a clean checkout of the pinned candidate. Use a
matching local tag. Do not push a tag to start the v3 build. Use Ubuntu 22.04,
natively or in a local container. Install the candidate toolchain with the
`x86_64-unknown-linux-musl` target and `llvm-tools-preview`, Zig 0.14.0, and
Python 3.14.11 for v3 only. The builder sets `PYTHON=/usr/bin/python3.14`.
Do not pass a legacy `PYTHON` override. Only pinned legacy voice candidates
need Bazel for the GNU voice runtime. Use absolute paths. For `v8_dir`,
supply the archive, bindings, checksum file, and
`release.json` from the release used by
[`setup-rusty-v8`](../../../../.github/actions/setup-rusty-v8/action.yml). The build uses
only tracked Cargo configuration and a private release cache.
It ignores host compiler flags and uses the tag's Bubblewrap source.

Follow the [host checks](procedure.md#before-local-release-work). Use
`SEN_V3_JOBS=1` for constrained builds. Keep the PGO validation report and
check its job count against the selected setting. Do not change optimization.

Use the [pinned image ID](../../../../scripts/musl-v3-builder.id) with
`docker run --pull=never --read-only`. The [builder recipe](../../../../scripts/Dockerfile.musl-v3)
adds CPython to the local Jammy toolchain without replacing system tools.
To provision it on the build host, run from the checkout root:

```bash
set -eu
base=sha256:8d9066fc98dd14657d31b5cd84878d4f9ca2068d558444543b9c0d340d8007c8
docker tag "$base" sen-local-musl-v3:20261129
image=$(cat scripts/musl-v3-builder.id)
built=$(docker build --quiet --platform linux/amd64 --pull=false \
  --build-arg SOURCE_DATE_EPOCH=1796734949 - < scripts/Dockerfile.musl-v3)
test "$built" = "$image"
docker run --rm --pull=never --read-only --network=none "$image" /usr/bin/python3.14 -IV
```

Stop on an ID mismatch. Verify a new builder and its host link before
changing the pin. Start with an empty release cache after a builder change.

For repeat releases, mount a dedicated, local, owner-only (0700) directory
outside disposable storage. Keep the compiler-visible path stable: mount the
cache at the former build output path and write each candidate's deliverables
to a separate directory. Do not lengthen embedded paths.
Set `SEN_V3_CACHE_DIR` to that path and `SEN_V3_BUILDER_ID` to the actual
`sha256:…` image ID from `docker image inspect`. Run that exact image with
`--read-only`. Mount the verified Rust toolchain read-only. Keep native tools
in the image, not on host mounts. Give the build writable private temporary
storage, home, diagnostics and output. Start with an empty cache. Never share with development builds,
seed from another target directory, or edit the cache. Use fresh candidate
outputs and keep V8 paths stable. The builder locks the cache, checks the
recipe, toolchain, V8 and PGO inputs and cache contents, and lets locked
Cargo select matching dependencies. After packaging, it removes workspace
artifacts before recording the cache digest. If verification fails or a build
was interrupted, preserve the suspect cache for inspection and use an empty
one. Without the mount and variables, the build stays private to `output`.

For native builds only, provision these system packages as root before building; the build does not run APT:

```bash
apt-get install ca-certificates curl openssl musl-tools pkg-config libcap-dev g++ clang libc++-dev libc++abi-dev lld xz-utils perl make
```

```bash
just build-release-v3 "$tag" "$output" "$v8_dir"
```

The v3 builder uses explicit LLD RELR packing and checks it on every first-party
executable before packaging. It builds each SEN executable separately, so that
one does not pull dependency features into another. The CLI and `codex-exec-server`
use Cargo's level `z`, with faster levels for the crates listed in
[the build script](../../../../scripts/build-release-v3.sh); `codex-app-server`
and the Code Mode host use `s`. Bubblewrap keeps its default optimization. The
build also compiles the pinned ripgrep, for x86-64-v3 and without unwind tables.

[The linker wrapper](../../../../scripts/pgo/link-v3.py) removes unwind tables
from every executable. Panics still print their file and line, but crash
backtraces are gone. For all four SEN binaries it also
applies a pinned list of functions, `scripts/pgo/<binary>-v3.order.gz`:

- LLD places the listed functions first, which keeps rarely used code out of memory.
- For the CLI, standalone app-server and executor, the linker groups read-only
  constants and jump tables referenced by those functions. This uses the
  current object's relocations, not a second training profile.
- For the CLI, executor and Code Mode host, LLVM shares repeated instruction
  sequences in cold code. The first 22,197 listed functions are protected to
  avoid slowing down frequent code.
- For the CLI and executor, LLVM groups frequently used basic blocks within
  each function and puts the remaining blocks in separate sections. The log
  reports `<binary> blocks: matched n/m functions` separately. These are exact
  object names, not proof that block IDs still identify the same code. A zero
  match fails the build. After compiler changes, substantial control-flow edits
  or a drop in coverage, [refresh the blocks](../../../../evals/footprint/README.md#refresh-cli-and-executor-blocks)
  before the function lists. Both v3 allocators use one arena and cap thread
  caches at 16 objects per small size class. Check concurrent requests too.

Sharing instructions loads the whole program: allow **23 GB of memory** for the CLI link.

[The compiler wrapper](../../../../scripts/v3-rustc.sh) gives every crate a fixed ID in
symbol names, so the lists survive a version bump and changed build settings. Dependency
updates still change names; the linker wrapper then matches them by crate and path. The
build log reports `<binary> layout: matched n/m Rust names`. Functions that no longer
match lose their place and protection, and each one can keep 64 KB of rarely used code
in memory: the CLI used 4 to 6 MB more with 2% unplaced, and 12 MB more with 10%.
Refresh the lists when fewer than 99% of the Rust names match, and after V8 or compiler
updates or large code changes. New lists invalidate the v3 build cache.

To refresh them, build once with `SEN_V3_STRIP=none`, then follow
[the footprint trainer](../../../../evals/footprint/README.md#refresh-v3-layout-and-outlining-protection).
It combines footprint and offline multi-session traces for the CLI list. The
executor and Code Mode host keep their separate QEMU scenarios. This does not
change the pinned compiler PGO profile.
Run the same trainer again with `--package` pointing to the unpacked standalone
server package (with `bin/codex-app-server`) and a separate output directory
for the fourth list. The trainer uses QEMU `-0 sen` to avoid re-exec and records app-idle,
turns, children and history, in that order for the standalone server. Compare
the new package with the previous release on independent workloads before
adopting the lists. Do not train or run QEMU during packaging.

Keep all six [v3 archives](contract.md#build-and-package) and their individual
`.provenance` files together in the output directory. Run the release-source
live check before uploading. Verify `tngo-workflow` derives the target-specific
installation directory before cutting it over to the new names.

Upload v3 once the release workflow has initialized the pinned tag, release,
and common installer for this candidate. The release can still be a draft.
Do not wait for the other targets or `main` sync.
Use Docker and a `GH_TOKEN` with Contents write access. Run from the unchanged
checkout of the exact release commit. Set `dispatch_checkout` to the absolute
checkout of the workflow dispatch SHA, and `v3_archive` to the absolute path of
the retained full CLI archive. A frozen ASM candidate keeps its `asm-package-`
archive name; a SEN candidate uses `sen-package-`. Do not rename the archive.

```bash
fork_repo=$(gh api repositories/1311776648 --jq .full_name)
GITHUB_WORKSPACE="$PWD" GITHUB_REPOSITORY="$fork_repo" \
  RELEASE_TAG="$tag" RELEASE_SHA="$(git rev-parse HEAD)" \
  python3 "$dispatch_checkout/.github/scripts/publish-fork-release.py" publish-v3 \
    --archive "$v3_archive"
```

The publisher reads the five sibling archives and verifies all six provenance
files. Upload all six archives first, verify and smoke-check the uploaded bytes,
and upload `SHA256SUMS-x86_64-unknown-linux-musl-v3` last. If v3 is first ready,
publish the draft as a normal release, not Latest. Do not replace existing
assets or change Latest. The installer selects v3 if glibc reports full support
and the selected release has the uploaded v3 checksum file, even if portable
Linux is not ready. Otherwise require the portable musl archive and checksum
file. A host without the glibc loader must use portable. If selected v3 payloads
are missing or fail verification, stop. Install the variants in separate
directories.

## Train the PGO profile

Use Linux with working Bubblewrap mount and PID namespaces. Use Python 3.11+ and a musl-instrumented CLI with its matching helper.
Profiles generated from a small local smoke can verify the instrumentation and
consumption pipeline but are not a substitute for a release workload.
Add `-Cprofile-generate=<private profile directory>` and
`-Cllvm-args=-pgo-instr-select=false` to the musl Rust flags. Rust 1.99 can
otherwise emit corrupt counters for select instructions. Set
`CFLAGS_x86_64_unknown_linux_musl=-fno-profile-generate` and
`CXXFLAGS_x86_64_unknown_linux_musl=-fno-profile-generate` for training so
`cc` does not mix Zig's instrumentation format with Rust's profiling runtime.
`setup.py` keeps the Rust counter setting and disables C/C++ profile use for
musl consumers. Merge with the training toolchain’s `llvm-profdata` and reject
any unreadable raw profile.
Set `PGO_INSTRUMENTED_BIN` to the CLI.
Set `PGO_TRAINING_DIR` to an empty, private directory outside tracked sources.
Run `python3 scripts/pgo/train.py` for one scripted multi-turn workflow against a
loopback Responses server. Tool calls and JavaScript execution are real. No
sign-in or source home is needed. Keep this profile separate from release data.

The v3 CLI has its own profile, pinned in
[`agent-linux-musl-v3-cli.json`](../../../../scripts/pgo/agent-linux-musl-v3-cli.json).
The other v3 executables and the standard build keep `agent-linux-musl.json`. Train it
from a v3 build with `-Cllvm-args=-preinline-threshold=20` added to the flags above;
`setup.py` applies the recorded `preinline_threshold` again when the profile is used.
Without it the CLI grows by about 3 MB. Link the training build without
`codex-v3.order.gz`: sharing instrumented code needs more than 30 GB of memory.
Run the [footprint scenarios](../../../../evals/footprint/README.md) offline: `app-idle`
once, `turns` three times, `children` twice, `history` once and `exec` twice. Leave
the terminal UI out of the merge, because its counters made the CLI 0.8 MB larger. Keep
it in the function list. The owner rarely uses the terminal UI and accepted 4% more CPU
and 1.3 MB more memory there. Then refresh the CLI function list on the new build.

For the full live workload, explicitly pass `--live` and set `CODEX_HOME` to
the authorized source home. Do not run it in release CI.

Live mode copies feature settings, disables System1 and `diagnostic_log_capture`,
and removes `RUST_LOG` and `CODEX_DIAGNOSTIC_LOG_CAPTURE` from the process environment.
Bubblewrap makes host files read-only and permits writes to private session and
profile paths. It does not restrict host reads or network access. Before starting
a turn, the harness verifies that the effective SQLite and log paths are
session-local and diagnostic log capture is disabled. The live monitor checks
these limits: 890 completions, 100M input tokens, 245K output tokens, 60 minutes,
or $4.90 API-equivalent. Actual charges are unknown. Never publish training homes,
histories, or credentials.

Before repinning, benchmark the old and new profiles on the same commit with
identical build settings and equivalent verified work. Use repeated paired
runs on a quiet host. Require at least **0.5% lower median paired CPU time**
on a representative workload, a repeatable improvement above measurement
noise, and no material regression in the measured workloads or latency.
Keep the existing pin if the result is inconclusive.

For a full live run, verify 10/15/20 root turns and parallel child peaks of
4/3/2. Check the cheap model, fixture results, and streaming. Merge verified
raw profiles from the live run and any deliberate coverage runs from the same
instrumented build with matching `llvm-profdata`. Exclude pipeline-smoke and
failed runs. Publish the indexed result and update both hashes and provenance.

Use the profile manifest for measured concurrency and provenance. Training does not
cover every production path. Keep runner disk and swap checks, and require a
successful full build before claiming runner feasibility.
