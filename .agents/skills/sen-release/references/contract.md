# Release contract

## Version

- Select the highest upstream `rust-v` prerelease tag by Semantic Versioning, regardless of creation/publication time or publication. Increment only its numeric patch by one; retain suffix: `rust-v0.162.0-alpha.18` → `v0.162.1-alpha.18`.
- For repeats, append one positive numeric counter: highest used plus one, without gaps. Preserve upstream identifiers; put the counter before build metadata. `alpha.18.1` precedes `alpha.18.2`; new upstream `alpha.19` starts `v0.162.1-alpha.19`. Installer accepts repeated numeric alpha/beta parts.
- Resume unfinished musl candidates first. Verify all required target sets, successful release verification for the highest musl release’s exact commit and main sync for registered candidates. Successful resumes count. Apply only recorded [Linux-only version exceptions](#linux-only-publication) and [v3 skips](#reuse-and-publish) for the exact tag and commit. Stop and ask if any required proof is missing, no upstream prerelease exists or the proposed version is not above every fork version.
- For version selection only, the three frozen musl releases through `v0.174.1-alpha.10` retain their historical tag/commit and checksum/asset contract. Older release tags still determine version ordering.
- For version selection only, the owner approved leaving [`v0.181.1-alpha.22`](https://github.com/trungnt13/sen/releases/tag/v0.181.1-alpha.22) and [`v0.181.1-alpha.32`](https://github.com/trungnt13/sen/releases/tag/v0.181.1-alpha.32) Linux-only after cancelling macOS in runs [51806035985](https://github.com/trungnt13/sen/actions/runs/51806035985) and [52179929572](https://github.com/trungnt13/sen/actions/runs/52179929572). Verify their frozen tags, releases, both Linux target sets and installers. Preserve the published assets and keep the versions occupied. Do not mark the releases complete or promote them to Latest. The same version-selection exception applies to [`v0.181.1-alpha.33`](https://github.com/trungnt13/sen/releases/tag/v0.181.1-alpha.33), published with `linux_only=true` in [run 52235738908](https://github.com/trungnt13/sen/actions/runs/52235738908). These exceptions do not apply to later releases.
- Create immutable `agent/release-<run-id>`, not a `main` version commit. Set `[workspace.package].version` in [`Cargo.toml`](../../../../codex-rs/Cargo.toml) and matching [`Cargo.lock`](../../../../codex-rs/Cargo.lock) workspace versions. Do not change dependencies.
- Tag, Cargo, and CLI `--version` must agree except prefixes. Tag renames do not change binary bytes. Never overwrite tags/assets or move candidates/tags on retries. Keep candidate branches for recovery and pre-policy bumps until the next successful release.

## Before local release work

After release approval, check the host before pinning or starting builds. Record
available RAM, free swap, memory pressure and swap traffic, free bytes and inodes
on build and temporary storage, and container limits. Check worktrees, leases,
processes, open files and locks. Compare with recent peak use and leave room
for active development. On the personal Linux builder, expect 48 GiB total
swap; verify it is active. Swap is not free RAM.

- Reclaim memory only by gracefully stopping confirmed orphaned release helpers
  or containers from finished work. Never stop active builds, editors, servers
  or other tasks. Do not drop system caches, cycle swap or change host settings.
- Follow the [cleanup rules](../../../../AGENTS.md#post-merge-cleanup).
  Remove only verified disposable, inactive release files and volumes. Preserve
  evidence, recovery assets, warm caches and anything with uncertain ownership.
  Never prune Docker or Cargo globally. Record removals and recheck headroom.
- Run at low CPU and I/O priority with explicit container limits. If headroom is
  marginal, reduce v3 to one job. If a single Fat LTO cannot fit safely, defer
  that build and report the blocker. Keep independent work moving.

## Build and package

Keep fork/upstream release workflows separate. Use GitHub-hosted runners:

| Platform | Target | Runner | Build timeout |
| --- | --- | --- | --- |
| macOS ARM64 | `aarch64-apple-darwin` | `macos-15` | 300 minutes |
| Linux x86_64 | `x86_64-unknown-linux-musl` | `ubuntu-22.04` | 330 minutes |

- Except for direct tag builds, allow 15 minutes beyond the build for setup,
  packaging, smoke checks, and uploads. Normal job limits are 315 minutes on
  macOS and 345 on Linux. For macOS postmerge and concurrency experiments, allow
  180 minutes to build and 195 minutes per job. Preserve optimization, flags,
  runner, and candidate on retries. Do not replace ready assets.
- Direct tag builds allow 190 minutes for lookup and 360 total minutes. Artifact lookup waits at most 150 minutes on macOS or 185 on Linux. A timeout fails; do not duplicate builds. Actual builds retain table limits; fresh candidates do not wait for postmerge.
- Keep Ubuntu 22.04 as the Linux build and acceptance baseline and test portable core execution on Alpine. Use a container before the 22.04 runner retires. The core must not require a libc loader.
- Use optimized `--release`, not `dev-small`. Inherit `debug = "none"` and `strip = true` for standard and v3 packages; do not archive separate debug symbols. Fix timeouts without weakening optimization. Keep shell commands compatible with macOS Bash 3.2, including `set -u` array expansion.
- Build `codex`, `codex-app-server`, `codex-code-mode-host`, and `codex-exec-server` from one commit/target/profile. Pass all four prebuilt executables to canonical packaging. The normal package uses `bin/codex`; the headless package uses `bin/codex-app-server`. Linux packages contain `codex-resources/bwrap` built from matching source and release profile; embed its final SHA-256 before building the entrypoints.
- Keep canonical layout/pinned ripgrep manifest. Include only required resources as regular executables with matching version/target metadata, including `execServer: "bin/codex-exec-server"`. Shared-server startup must recognize/validate the package without host helpers.
- Publish these six `.tar.gz` archives for each of `x86_64-unknown-linux-musl`, `aarch64-apple-darwin`, and `x86_64-unknown-linux-musl-v3`:

  | Archive | Contents |
  | --- | --- |
  | `sen-package-<target>.tar.gz` | Full CLI package |
  | `sen-app-server-package-<target>.tar.gz` | Headless app-server package |
  | `sen-<target>.tar.gz` | `bin/codex` only |
  | `sen-app-server-<target>.tar.gz` | `codex-app-server` only |
  | `sen-code-mode-host-<target>.tar.gz` | `codex-code-mode-host` only |
  | `sen-exec-server-<target>.tar.gz` | Standalone executor package: `bin/codex-exec-server`, `codex-package.json`, `codex-path/rg`, and Linux `codex-resources/bwrap` |

- Each `SHA256SUMS-<target>` covers exactly these six archives and the pinned [`install.sh`](../../../../scripts/install/install.sh). Do not publish aggregate `SHA256SUMS`, legacy archive aliases, source trees, or logs.
- Pin builds, packaging, installer bytes, checks, and reuse to candidate SHA. Pin orchestration to dispatch SHA; save controls before checkout. Never fetch newer controls mid-run. Tag builds use the verified exact tagged SHA. Candidate packaging may precede tagging.
- Before upload, run [native smoke](../../../../.github/scripts/smoke-codex-archive.py) on the complete target set. Check the package manifests, required resources, versions, help commands, and exact single-executable archives against the packaged executables. Code-mode-host `--version` is not required. Record binary/archive sizes.
- Linux core executables, bundled Bubblewrap, and ripgrep must have no ELF interpreter, shared-library requirements, or GLIBC version imports. Verify the same package on clean Ubuntu 22.04 and Alpine. New Linux packages omit the GNU voice sidecar. When recovering a pinned legacy package that includes it, verify the separate voice runtime on Ubuntu without requiring it for CLI startup.
- No Apple signing/notarization, paid Apple membership, Azure Key Vault, release secrets, or self-hosted runners. Use the system shell; no patched zsh or unrelated helper bundles. Preserve sandbox/security defaults.
- Build new Linux packages with [upstream musl tools](../../../../.github/scripts/install-musl-build-tools.sh) and Zig 0.14.0; add `-Clink-arg=-Wl,--no-dynamic-linker` to get static PIE. Retain `AWS_LC_SYS_NO_JITTER_ENTROPY` and verify the target-matched V8 dependency through [`setup-rusty-v8`](../../../../.github/actions/setup-rusty-v8/action.yml). Install Python 3.11+ on Ubuntu 22.04.
- Keep the bounded musl jemalloc configuration and Linux Tokio worker caps. Measure before changing those defaults. Use musl only for Linux CLI release assets. Preserve already-published assets without consuming obsolete Linux CLI builds.
- Agree intent before adding platforms, DMGs, optional resources, npm, R2, WinGet, or website/OpenAI-only publishing.

## V8 dependency release

Build V8 separately only when version/target/baseline lacks a verified fork release. Use [`fork-v8-release.yml`](../../../../.github/workflows/fork-v8-release.yml) and `sen-v8-v<exact resolved v8 crate version>-musl.2` for Linux musl. Keep the matching macOS pair in `sen-v8-v<version>-glibc2.35.2`. The published 152.2.0 pairs keep their immutable `asm-v8-v` tags.

- Manual branch dispatch defaults to build-only. Explicit `publish=true` builds/smokes, then tags/publishes at that commit. Tag pushes also publish. Tag moves or published-asset replacement need approval.

- Reuse unchanged verified inputs. Same-version archive reuse for Cargo rebases/releases has standing approval only when independent review proves Cargo ABI, bindings, and full dependency-closure compatibility. Native consumer build/JavaScript/sandbox checks must pass. Record omitted source-recipe fixes; never claim source equivalence. Ask for incompatible dependencies/bindings, changed baselines, unsafe reuse, or ambiguous intent. Never replace published assets.
- Do not reuse V8 152.2.0's original `glibc2.35` pair: CppGC sizes and typed-array threshold bindings are stale. Preserve its assets. `glibc2.35.2` rebuilt matching source-generated archives/bindings with Chromium C++ runtime isolation. `musl.2` adds the [smaller V8 for the Code Mode host](../../../../third_party/v8/README.md). macOS keeps `glibc2.35.2` until a `glibc2.35.3` pair with the same change is published and verified.
- Build only optimized sandbox/pointer-compression pairs for macOS ARM64/Linux x86_64 musl. Use existing Bazel source pair/staging helper locally on GitHub-hosted runners. No BuildBuddy, remote execution, paid infrastructure, or broad suites. Retain required static-library symbols.
- Require both native `codex-v8-poc` sandbox/JavaScript smokes, including ignored CppGC ABI checks on the selected target. Use the archive for the exact consuming target.
- Publish each target's archive, Rust binding, and two-file manifest only. Use a normal release, **not Latest**, without installer; keep it separate from CLI discovery.
- Before the first consuming `main` push, publish/verify both new version/generation pairs. CI/CLI releases use only matching verified fork V8. Verify GitHub SHA-256 digests and exact manifest names/hashes. Missing/bad assets fail without upstream fallback. Preserve upstream action paths for other workflows.

## Reuse and publish

Serialize releases. Finish without later chat actions or token-push-triggered workflows. Require publication approval before pushing any release-triggering tag, including inherited tags. Release tags must already contain correct Cargo versions.

Use [artifact lookup](../../../../.github/scripts/find-postmerge-artifacts.sh) for an unexpired `sen-dist-<target>` bundle from the current dispatch or original candidate run. Tag builds may reuse a successful same-repo postmerge job dispatched on `main` at the exact tagged SHA. Require all six exact archive names and recheck the full bundle before reuse. Wait for matching active runs, not other platforms. Do not duplicate builds or rebuild uploaded archives. Timeouts, API errors, and malformed bundles fail; they are not cache misses.

1. Create the pinned tag, draft, and common installer once. Resume uploads only when names, sizes, and digests match.
2. Independently build/reuse/check/upload each required target set (see [Linux-only publication](#linux-only-publication)). Verify the GitHub digests of all six archives and the pinned installer; smoke the downloaded set. Upload `SHA256SUMS-<target>` last as the readiness marker. Do not wait for the other targets.
3. At first readiness, publish a non-draft normal release, including `alpha`, **not Latest**. Append other checked assets. Keep payloads immutable by policy. GitHub's immutable-release setting must stay disabled for append-only publication; never change it automatically.
4. For full releases, on Ubuntu download both standard sets and verify their digests, manifests and pinned installer before marking Latest. Merge the candidate into `origin/main` only after this finalization succeeds. Preserve concurrent changes; stop on version conflicts. Prefer fast-forwards; necessary rewrites follow push permissions. Linux v3 does not gate Latest or main sync. It is still required for release completion and next-version selection unless the owner approves and records a skip for the exact tag and commit.
5. Verify ready targets; resume only missing work. For a standard target with all six archives but no marker, recover and verify the exact public bytes, even after Actions expiry. If only some archives were uploaded, require the exact target artifact to finish the set; stop if it is unavailable. Keep the v3 build output for v3 recovery. Leave previously published assets unchanged.

For downstream updates, require a Latest release with both standard target sets. Select the highest published version with a compatible ready target; macOS must not select Linux-only. The SEN installer defaults to Latest; explicit `--release` may install a compatible ready target from a non-Latest release. Read historical ASM assets under their original names. Do not republish older releases or add ASM aliases to new releases.

## Linux-only publication

If Apple Silicon would delay a release or cannot be built, obtain approval for that candidate. Set `linux_only=true` on dispatch and resume. Follow the normal [per-target checks and publication order](#reuse-and-publish) for both Linux targets. Skip macOS, Latest promotion and main sync.

Publication does not complete the release. Before selecting the next version, finish the outstanding release or obtain and record a separate owner exception for the exact tag and commit. That exception permits version selection only.

## Installer

- Use only GitHub `v*` releases from `trungnt13/sen`. By default, install its complete `sen-package-<target>.tar.gz` (or `asm-package-<target>.tar.gz` for a historical ASM release). Require `SHA256SUMS-<target>` with the exact seven entries in that release's one namespace; verify GitHub digests for the manifest, selected archive, and pinned installer. Never fall back from invalid SEN assets or use an aggregate manifest.
- Only on explicit selection, install `app-server` from the complete headless package or `exec-server` from its standalone package. Reject legacy single-binary executor archives rather than silently relying on system helpers. Use the same target, digest and version checks. Keep separate `current` links under `packages/asm-standalone/<component>` and expose only `sen-<component>` for each. Do not start services or change CLI links.
- Require a declared `execServer` and its exact regular executable in all three packages on both platforms. Reject incomplete packages.
- Reject unsupported architectures. On Linux, select v3 when the glibc loader confirms full x86-64-v3 support and the v3 checksum manifest is uploaded. Otherwise require the portable musl archive and manifest. Portable Linux installs and runs without glibc. Preserve immutable assets, target-qualified package directories, and shared config/state. Do not fall back on missing or invalid assets for a selected v3 package.
- Preserve `--release`, `CODEX_HOME`, `CODEX_INSTALL_DIR`, locking, and safe `current` selection. Store in `packages/asm-standalone`. For CLI installs, link both `sen` (primary) and `codex` (compatibility) to `current/bin/codex`. Preserve upstream packages/update markers and shared Codex config/state.
- Only the owner or an agent acting on their request updates an installation. No OpenAI/CDN/legacy npm downloads, daemon-only installs, or `auto-update-version` writes. Do not port upstream standalone-release pruning. Preserve fork packages/layout.
- Allow explicit SEN package updates per the [fork guide](../../../../docs/porting-from-codex.md#release-and-installation). Disable automatic checks, prompts and daemon update loops regardless of settings/markers. CLI/daemon must not install/download upstream releases. Preserve ordinary daemon startup/restart separately.

## Build experiment

Optional `macos_concurrency_experiment` compares cold same-commit `macos-15` builds with 2/3 Cargo jobs and otherwise equal settings. Save separate timing/resource/size/smoke results. No postmerge reuse or publication, even on tags. Measure before changing defaults; one run does not prove general speedup.
