# SEN fork guide

Use this fork for Trung Ngo’s personal work. This guide governs fork intent, validation, supported platforms and delivery. It takes precedence over conflicting instructions in [AGENTS.md](../AGENTS.md) and task skills. Keep other coding, formatting and generator rules. Read the relevant task skill before starting. Skills do not grant approval.

Keep changes small and preserve published history. Resolve mechanical conflicts without asking. Ask before changing fork intent. Record current rules here, verification in the PR and outstanding upstream work in [#464](https://github.com/trungnt13/sen/issues/464). A rule is not proof of implementation or publication.

**Do not let legacy resume compatibility block or complicate new changes.** It is an intentional, acceptable trade-off if some older sessions can no longer resume. Do not retain retired models, routes or adapters solely for resume. Note affected sessions in the PR rather than treating that limitation as a release blocker. Preserve saved history and never silently reroute it to another provider.

[Development](#development-workflow) · [Sync](#upstream-sync) · [Compatibility](#shared-compatibility-gate) · [Releases](#platforms-and-ci) · [Runtime](#runtime-boundaries) · [System1](#system1) · [Context and tools](#context-and-tools) · [Agents](#agents-and-history) · [TUI](#tui-and-desktop)

## Development workflow

### Start or resume

- Inspect status, branches and worktrees before edits and after resume; check remotes and fork history before syncing or pushing. Investigate overlapping work in Git and relevant sessions.
- Use one named `codex/` branch and one staging owner per checkout. Prefer `python3 scripts/dev-worktree.py acquire codex/<task>`; supply `--owner <id>` if `CODEX_THREAD_ID` is unset. Use separate `--slot <name>` worktrees for concurrent tasks. Coordinate shared files.
- Keep the checkout and lease through validation and PR review. Never clear another owner’s lease or discard work. Use another slot if blocked. Get permission before committing or stashing unrelated edits and verify restoration before dropping an authorized stash.

### Build the binary first

For local builds and handoffs, follow [sen-build](../.agents/skills/sen-build/SKILL.md). Build and copy the CLI and Code Mode host together from one checkout, target and profile. Preserve the verified pair and its hashes. Do not replace installed binaries without approval.

Check disk space before Cargo. For heavy builds on `tn`, verify both target and intermediate paths are on task-owned ext4 build storage, not root or another worktree’s volume. Override shared defaults as needed. During syncs and releases, record free space and safe removals. Ask if space remains insufficient.

[Local Cargo wrapper](../scripts/local-cargo.py) rules:

- Ordinary local recipes, generators, package assembly, source runners and VS Code Rust checks use `dev-small`. Pass `--profile dev-small` to direct Cargo builds, runs, checks and Clippy. Preserve explicit overrides; nextest uses `--cargo-profile` for Cargo, not `--profile`. Leave CI, benchmarks, Dylint, Windows setup, sandbox smoke utilities and VS Code run/test profiles alone.
- Give each checkout its own cache in main’s `codex-rs/target/checkouts/`, so builds in different checkouts never wait for each other. Keep the checkout’s absolute [Rust wrapper](../scripts/local-rustc-workspace.sh) so explicit shared targets stay isolated. Honor overrides, including disabling, with private targets when isolation is lost.
- Serialize build, check, Clippy and nextest within a checkout only. Keep paths stable, preserve `CARGO_LOG`, and inspect main’s `.agents/dev-build-cache/<date>/` inputs and fingerprint reasons before diagnosing a rebuild. Preserve interactive I/O without holding the build lock through execution. Let Cargo finish before switching or releasing a checkout. Do not kill Rust commands by PID.
- While editing, run `just check -p <crate>` until it compiles. Run `just build-dev` when a binary is needed.
- On Linux, each managed build removes other checkouts’ caches after two idle days, or after one idle hour, oldest first, while free space is below 200 GiB. It also removes its own incremental state after two days. Skip caches whose wrapper or Cargo lock is held or that contain a running executable. Never prune explicit targets. Log removals.

### Validate narrowly

**Run all development checks locally.** Do not start, retry or wait for GitHub CI during PR iteration. If no local Apple Silicon Mac is available, skip macOS checks and record the gap. Do not block PR readiness on a hosted runner.

Check changed inputs, conflicts and fork interactions. Trace affected app-server APIs, raw events (including experimental `rawResponseItem/*`), CLI arguments, config and saved sessions. Apply each relevant row. For upstream rebases, follow the [local sync rules](#local-validation-for-upstream-rebases).

| Change | Required evidence |
| --- | --- |
| Prose | Review wording, links and anchors. Run `git diff --check`. |
| Scripts and workflows | Exercise changed scripts on a small case. Run `actionlint` on changed workflows. Build only for affected packaging or approved experiments. |
| Runtime, UI or bundled data | Trace streaming and completion. Pass a [live check](../.agents/skills/sen-live-check/SKILL.md) with the verified pair before PR readiness. Confirm changed bundled values in that run. |
| Shared config, history or protocol | Apply the [config rules](#shared-config-compatibility) and [compatibility gate](#shared-compatibility-gate) as applicable. |

Skip provider inference for prose and tooling changes that cannot affect runtime behavior. For live checks, state the expected result and run one small real scenario. Mocks and clean merges do not prove behavior. Stop on success. If output, errors, latency, memory or token use degrade unexpectedly, compare with the base build. Within live-check limits, broaden to longer sessions, more turns or agents, resume and other affected providers until the cause and extent are clear. Fix and rerun the failing and original scenarios. Otherwise ask before widening checks. Use specialized builds only when required to reproduce affected behavior or requested.

- Run `just fmt --files <paths>` for changed code, including Rust child modules (use `--` before leading hyphens). Use `just fmt --rust` only when needed. For large Rust changes, scope `just fix -p <crate>` to affected crates.
- Run required generators. Keep schemas, locks and Bazel inputs current. Regenerate on conflicts or doubt.
- Update affected existing snapshots with focused runs. Otherwise run tests only on explicit request or to repair existing cases. Never add tests or extend coverage without an explicit request. Preserve checks for retained behavior. Fix existing cases only for compilation or required output. Remove only tests and exclusive snapshots for intentionally removed features and unused helpers. Never weaken checks to hide regressions or avoid mocks.
- Target requested benchmarks with `cargo bench -p <crate> --bench <target>`. Avoid workspace-wide `just bench` and `just bench-smoke` unless explicitly requested.
- Reuse evidence only when effective source, generated files, dependencies, toolchain, features, flags and binary provenance still match. If base or version changes affect build inputs, rebuild the pair and repeat affected checks before merge. Never copy fingerprints to simulate freshness. Report gaps and verify CI before claiming it passed.

### System1 evals

Use the opt-in [Harbor runner](../evals/system1/README.md) to compare releases, models or System1 configurations, one variable at a time. Keep the five custom Python tasks in [evals/system1/tasks](../evals/system1/tasks/). The `private` group means SEN-authored. Keep credentials and results outside Git. Check graders with `--check` without model calls. Do not run live evaluation matrices in routine validation or CI.

[Harness calibration](../evals/harness/README.md) shares [Harbor infrastructure](../evals/infra/) with System1. Keep the pinned engineering tasks, the small `golden` group for frequent comparisons and the [Fixed Medium](../evals/harness/fixed-medium.toml) baseline separate from System1’s short reasoning suite. Use `--configs` to compare complete profiles such as [SEN Optimized](../evals/harness/sen-optimized.toml) with one binary and one model. Use [API-key or Codex login authentication](../evals/harness/README.md#authentication). Prepare harness images online with `--prepare`. Check controls and grade offline, restrict live agent networking to inference and Decisions endpoints in use, and keep audit evidence private. [V8](../evals/v8/README.md) measures the host without providers or Harbor. [Footprint](../evals/footprint/README.md) compares the memory and latency of two packages.

### Shared config compatibility

- Managed policy, MDM and administrator controls are outside SEN’s scope. Do not add policy gates to fork code or reviews. Preserve inherited compatibility plumbing. SEN skips Unix system `requirements.toml` and `managed_config.toml`, customer-hosted policy enrollment and managed gateways.
- Put new SEN-only settings at top level rather than extending strict upstream tables. Use a SEN-only profile for strict or warning-free stock startup. Validate in separate private `CODEX_HOME` directories: SEN applies the setting and stock `config/read` returns a non-default file value. Startup alone proves neither.

### Desktop SSH tests

Follow [sen-desktop-ssh-test](../.agents/skills/sen-desktop-ssh-test/SKILL.md) and live-check isolation. Preserve the normal backend. Verify [teardown](../.agents/skills/sen-desktop-ssh-test/references/setup.md#teardown-gate) after each test, not at merge.

### Push permissions

- Implementation requests allow task-branch commits, pushes, and PRs. They do not allow direct implementation on `main`.
- An explicit upstream rebase request authorizes merging its sync PR after required checks. For other PRs, including features, get explicit merge approval.
- In scope, use `--force-with-lease` on fork branches, including `main`, without separate permission. Plain `--force`, tag moves, discarding work, and releases still need approval.
- Push explicit refs with `--no-follow-tags`. Never push all tags.
- Before a lease-protected push, fetch and preserve remote-only work, including release workflow commits. Use an explicit lease against the inspected tip. Do not refresh a failed lease and retry blindly.

### Commit, open a PR, report

Use PRs against `main` for code, documentation and syncs. Refresh the base before updating the branch and again before merge. Reconcile concurrent edits without loss. Inspect all exposed conflicts before asking for a decision; give a recommendation.

- The lead owns validation, delegated changes and delivery. Stage only completed work and inspect the staged diff. Use `Trung Ngo <1390402+trungnt13@users.noreply.github.com>`; check both `git var GIT_AUTHOR_IDENT` and `git var GIT_COMMITTER_IDENT`. Ask before rewriting published history solely for attribution.
- Disable automatic attribution. Verify authored commits and published PR/MR text contain no AI credits, co-author trailers, generated-by lines or session links, including delegated output. Preserve required third-party notices. Discuss attribution only on request.
- Commit, push the task branch and open a review-ready PR. If blocked, commit finished work and distinguish blockers from outstanding work. Report the branch, commit, push status, PR URL, checks, omissions and gaps in one current record. Readiness is not merge authorization. Finish authorized merges and cleanup before reporting integration.

### Post-merge cleanup

1. Confirm the PR merged and local `main` contains the changes. Check content after squash or rebase. Inspect status, leases, worktrees, processes and task-owned artifacts, including delegated work. Closure alone does not authorize removal.
2. Keep private evidence of commands, checks, source and binary identity, required logs and rollouts. Retain failures through triage and binaries for rollback, deployment, release, handoff or active use. Never commit credentials or personal history.
3. Stop only verified task processes. Remove disposable outputs, test homes, scratch files and temporary services. Preserve user state, installed packages, shared or warm caches, reusable SSH setup and uncertain resources. No broad globs or blanket `cargo clean`. Account removal, deployment and shared-server restarts need separate approval.
4. After **each sync or release**, remove its disposable artifacts and volumes on `/media/data`. First retain evidence and verified binaries elsewhere; confirm completed checks, ownership, exact backing file, locks and no consumers before unmounting and deleting. Never touch another task’s storage.
5. Once clean local `main` contains the branch tip, run `python3 scripts/dev-worktree.py release codex/<task>` with the original slot and owner. Keep detached reusable checkouts. Archive idle app-managed trees with the app tool. Remove other task trees only if no uncommitted, untracked, ignored or retained files remain.
6. Delete PR-only branches only after proving integration and no owner, consumer or unique work remains. Never bypass release checks or force deletion. Verify and report removals, leases, retained artifacts and blockers.

## Upstream sync

Fork: [`trungnt13/sen`](https://github.com/trungnt13/sen) (`origin`). Parent: [`openai/codex`](https://github.com/openai/codex) (`upstream`). Verify URLs before fetching. Follow [sen-upstream-sync](../.agents/skills/sen-upstream-sync/SKILL.md) for conflict reuse, source review and evidence.

Pin the baseline and upstream target. Integrate the whole range by merge to preserve published history, including for a routine “rebase” request. Rebase unpublished work only unless explicitly authorized otherwise. Use `git cherry-pick -x` for targeted ports. Review reused resolutions before staging.

### Live backend model catalog

Last incorporated commit: `966b4b198f0ab6743ef3b98460abec5cd198d910`, 2026-12-27. Subject: Support checked binary file downloads over exec-server Noise connections (#71239).

Advance this marker only in a full sync PR after verifying commit metadata and ancestry. For every sync fetch the live authenticated catalog using the [sync procedure](../.agents/skills/sen-upstream-sync/references/procedure.md). Save private timestamped JSON and compare with bundled metadata. Report the evidence path and relevant changes, or the blocker. Neither cached data nor discovery proves inference. Do not change defaults automatically.

### Deferred upstream improvements

Before opening or updating a sync or port PR, add every meaningful skipped or partially ported improvement to [the shared checklist](https://github.com/trungnt13/sen/issues/464). Update existing entries rather than duplicating them. Link the upstream change, explain the remaining impact and blocker, and state how to verify completion. Reference the checklist in the PR and report any failed update as a blocker.

Keep only outstanding work relevant to supported SEN workflows. Exclude intentional product differences and equivalent implementations. After each sync or follow-up merges, check affected entries against `main` and remove resolved or superseded items. Upstream ancestry alone does not prove a port landed.

Use the [Full Access workflow](#full-access-and-restricted-execution) to judge performance ports. Keep security, correctness and compatibility fixes for restricted execution. Do not expand sandbox features or track sandbox-only optimizations without a demonstrated need in a supported workflow.

### Local validation for upstream rebases

- Keep builds, generators and focused compatibility checks local. Run no provider inference by default; the read-only catalog check still applies.
- Include `[skip ci]` in each new sync PR head commit. Do not start, retry or wait for hosted CI unless requested. Do not bypass branch protection. Report gaps and ask before expanding checks.

### Built-in instruction changes

- Review the full upstream diff and SEN's resolution. Check inline text, bundled prompts and skills, tool descriptions, and review rubrics.
- In each rebase report and sync PR, list changes to text, selection, assembly, and delivery. State if there are none.
- For each change, link the source. State who receives the text, when it applies, and what SEN kept or changed.
- Separate built-in text from user overrides and provider additions. Source review does not prove delivery.

### Shared compatibility gate

Apply even to conflict-free syncs and to any saved-cache or wire change. This does not authorize additional tests or paid matrices.

1. Map all affected writers and readers, including stock consumers. Trace caches, migrations, serialization, app-server responses, raw events, and live notifications. Review consumers as well as producers. For new mandatory handshakes, inspect existing clients, fixtures, and reconnects.
2. Keep fork-only formats and migrations in SEN-owned versioned caches, never stock caches. Preserve native canonical rollouts, thread IDs, and shared metadata. For incompatible formats or migration-number or checksum collisions, change the SEN namespace. Never rewrite applied migration checksums.
3. Gate fork wire extensions with explicit versioned feature capabilities, not `experimentalApi`, client names, or versions. Verify ordinary behavior without opt-in.
4. Before resume or warming, check cold timeline, search, turn, and item reads in separate private homes. Include fresh candidate-written history when writers change. Hand bounded saved history to an independent supported stock reader. Then check read/resume and warm-cache reuse. Cover affected paging directions, hidden-only rows, and cursor contracts. Where affected, check opted-in and opted-out SEN clients concurrently.
5. Record actual backend and client executables, versions, hashes, hosts, and `CODEX_HOME`. Launcher versions do not prove backend identity. Resume-assisted reads do not prove cold reads or UI rendering. Record unchecked platforms and consumer boundaries. Provider turns and packaging or version checks do not prove interoperability.

Block on missing required evidence or unresolved findings except for the legacy resume trade-off above and the narrow stock-reader exception below. Recheck relevant inputs if the base moves.

For stock-cache contamination from an older ASM writer, recover manually only. Verify the reader, host, version, hash and home. Stop all writers, back up the derived database and WAL/SHM, then quarantine and rebuild only that cache. Preserve canonical history and shared state. Never reuse the old writer against the recovered home.

#### Known upstream cold-history limitation

For ordinary text, stock Codex may find a thread but return empty cold timeline, turn or item pages. Report this as a limitation, **not a pass**. No new approval is needed if isolated checks show exact SEN cold reads, exact stock resume and warm reopen, and unchanged original rollout bytes. Ask if the behavior changes or evidence is incomplete. This does not cover voice, data loss, SEN regressions or other failures.

#### Upstream voice-history reader boundary

Older stock readers may skip `Frame`, `TurnInputAccepted` and `SessionEndInputSaved`. Exact voice interchange requires an independent reader containing [upstream `5943d7acdf`](https://github.com/openai/codex/commit/5943d7acdf01b293c950397844dd37aa70779df4) or later. Verify voice separately; successful resume does not prove exact replay or Desktop behavior. Never rewrite saved records to fit older readers.

## Platforms and CI

Fork CI and releases support **Apple Silicon macOS and x86-64 Linux**. Preserve mixed app-server/exec-server compatibility on supported platforms. Inherited Windows support is best-effort, not a development or release gate. Do not require Windows-specific work or Intel macOS builds. Port relevant action, toolchain, security and build fixes without broadening matrices. Get approval for other inherited workflow changes.

- Use GitHub CI for PR validation only if needed immediately before merge, on the final candidate. This includes the [V8 canary](../.github/workflows/v8-canary.yml), which does not run automatically on PRs. Keep release verification separate. [CLA](../.github/workflows/cla.yml) restricts its job to `openai`.
- Use standard GitHub-hosted runners. Get explicit approval for paid larger runners. For Apple Silicon, V8 canary uses `macos-15` and two Bazel jobs to limit runner memory use.
- [Blocking CI](../.github/workflows/blocking-ci.yml) and [postmerge CI](../.github/workflows/postmerge-ci.yml) are manual-only `workflow_dispatch`, never automatic or required.
- Blocking CI keeps workspace formatting, production Clippy, and result collection. Cover `codex-cli`, `codex-tui`, `codex-core`, and `codex-config` on both standard targets. Preserve `--lib --bin codex -- -D warnings`. No test-target matrix, `cargo shear`, or warning suppression. Check other affected packages narrowly.
- Postmerge CI keeps optimized builds, packaging, smoke checks, uploads, diagnostics, and results for targeted cross-platform checks. Do not run it for every merge. Report existing failures separately.

### Release and installation

Follow [sen-release](../.agents/skills/sen-release/SKILL.md) and its [release contract](../.agents/skills/sen-release/references/contract.md) for versioning, recovery, immutable assets, packaging and verification. Use [sen-v8-release](../.agents/skills/sen-v8-release/SKILL.md) for missing dependencies. Publication, installation and restarts are separate authorizations.

| Release target | Build | Optimization |
| --- | --- | --- |
| `aarch64-apple-darwin` | Hosted standard | No PGO |
| `x86_64-unknown-linux-musl` | Hosted standard; static, Ubuntu 22.04 and Alpine checks | Thin LTO, 4 codegen units, PGO |
| `x86_64-unknown-linux-musl-v3` | Independent local build | Fat LTO, 1 codegen unit, PGO |

- Build `codex`, `codex-app-server`, `codex-code-mode-host` and `codex-exec-server` together per target from the pinned candidate. Release and postmerge builds use `opt-level = "s"` and abort on panic. Build Linux Bubblewrap separately without PGO or the size override. Use explicit LLD RELR packing for both Linux variants including Bubblewrap. The x86-64-v3 package builds each program separately with [its own optimization levels and layout](../.agents/skills/sen-release/references/linux.md#linux-v3-package). Build native V8 separately with `fork-v8-local` (`-Os`, but `-O2` for its hot paths); publish and verify matching archive/binding pairs before changing pins.
- Reuse the pinned profile. For [PGO training](../.agents/skills/sen-release/references/linux.md#train-the-pgo-profile), require at least **0.5% lower median paired CPU time** on the same commit, repeatable above noise with equivalent work, identical settings and no material regression.
- Publish each verified target independently: six `sen-*.tar.gz` archives and its `SHA256SUMS-<target>` marker last, covering those archives and the common installer. Publish on first readiness; mark Latest after both standard sets are ready. Run native smoke checks on the build runners before publishing each marker. Gate main sync on Ubuntu verification of both published standard sets and Latest promotion. Unless the owner explicitly approves a skip, v3 is required for completion, not for Latest or main sync.
- [Installation](../README.md#install-or-update-sen) defaults to the full CLI package. Expose `sen` and a compatible `codex` link to the same executable. Server installs are independent: `app-server` installs the complete headless package as `sen-app-server`; `exec-server` installs `sen-exec-server` without Core, CLI, app-server or Code Mode host. All three include private `rg` and matching Linux `bwrap`. Do not start services or change CLI links on server install.
- Use only verified target sets. Preserve historical ASM names and older Linux voice-package reads; do not ship the GNU voice sidecar or add legacy aliases to new releases. Keep automatic checks, prompts, daemon update loops and upstream downloads disabled.
- On request, `sen update`, `sen-app-server update` and `sen-exec-server update` use the embedded SEN installer to switch only the invoking package’s `current` link to a verified newer Latest release. Preserve running processes and visible links. The [sen-update skill](../codex-rs/skills/src/assets/samples/sen-update/SKILL.md) defaults to the shell host’s owning package (`SEN_PACKAGE_BIN`). Target other servers through existing authorized host access. Restart separately.

### Release dependencies and resource limits

Keep Tokio’s test clock and JWT PEM fixtures in dev-dependencies, including the test clock in the test-support crates. Workspace binary selection can otherwise enable these features in release builds. Use Tokio for the Linux desktop portal, the existing flate2 backend for ZIP deflate, forward-only MIME lookup and OS information without serialization.

Use rustls with AWS-LC and native trust roots, and omit the native-TLS fallback. Bound ordinary SQLite pools to two connections and their page caches to 2,000 KiB per connection, retaining the tighter 512 KiB cache for goals and queues. Tune musl jemalloc for lower idle retention and omit optional Rust unwind tables from Linux panic-abort release builds.

### GNU malloc startup limits

In native GNU/Linux builds, keep the system allocator. Before threads start, the CLI and Code Mode host cap glibc at two arenas unless `MALLOC_ARENA_MAX` is set. Only the CLI sets the mmap threshold to 128 KiB so large startup buffers can be returned independently instead of raising the adaptive threshold. Skip this threshold change with explicit mmap, trim or top-pad settings or `GLIBC_TUNABLES`. Fewer arenas can increase contention; separate mappings can add system calls. Neither setting affects the musl or macOS release allocator.

### Tokio worker cap

**Do not change the Linux x86-64-v3 musl PGO default of `min(available CPUs, 4)` without explicit owner approval.** Preserve it during upstream syncs and memory tuning. Four gives concurrent sessions more scheduling capacity than two while limiting the memory and idle CPU cost of extra workers. This is a policy choice, not a measured optimum.

Worker count does not prevent child termination when a Tokio worker retires. Keep [Linux child creation](../codex-rs/utils/pty/src/linux_spawn.rs) on process-lifetime threads because Linux delivers the parent-death signal when the creating thread exits.

For other [Linux multi-thread builds](../codex-rs/arg0/src/lib.rs), keep the cap at `min(available CPUs, 8)`. Honor `TOKIO_WORKER_THREADS` on all Linux builds. The [Code Mode host](../codex-rs/code-mode-host/src/main.rs) uses a current-thread runtime. Keep macOS and Windows defaults.

### SEN branding

Use SEN in the README, repository description, release and workflow text, terminal title, installer, TUI and CLI help. Use `sen` in hints. Credit OpenAI Codex. Preserve upstream product names, executable filenames, parsing, helper dispatch, model-visible prompts, markers and internal identifiers. Do not rewrite published assets, upstream installers or links.

On Linux, set `/proc/self/comm` for normal CLI/app-server/code-mode-host/exec-server to `sen`/`sen-app-server`/`sen-code-host`/`sen-exec-server`, respectively. UI plugin helpers share `sen-code-host`. CLI-dispatched sandbox/filesystem helpers keep upstream labels. Preserve filenames, command arguments, helper dispatch, package discovery, and protocol identity. Leave other platforms unchanged. Warn on label failure without blocking startup.

On Linux, display `sen` as argv[0] for normal CLI and standalone app-server commands. Use `sen-code-mode-host` for Code Mode host (including UI plugin mode) and `sen-exec-server` for standalone executor. Preserve every trailing argument and keep the list visible. Set the name at spawn for same-executable managed daemon launches and the packaged Code Mode sibling. Otherwise re-exec if needed at startup before consuming startup environment or creating helper aliases. Retain helper dispatch and canonical help/error names. External name-based monitoring must use the new labels. Executable-path discovery stays unchanged.

## Runtime boundaries

Keep Desktop protocol and config compatibility, canonical rollouts and the effective permissions and approval policy of each request. Preserve inherited cloud configuration for Desktop startup; it does not enable Cloud conversations. Do not restore retired implementations when resolving conflicts. A surviving config key or reader does not imply a runnable feature.

| Area | Preserve | Exclude |
| --- | --- | --- |
| Execution | Local execution, Noise, Desktop SSH proxy, workspace delegation, `exec` and `review` | Direct exec-server transport and AWS signing, managed network proxy and credential broker, TCP tunnel, workload identity, `--oss` |
| Approvals | User review when policy permits it, legacy Guardian data and policy decoding. Reject requests requiring the unavailable reviewer. | Guardian engines and pools, new Guardian context, automatic substitution of another reviewer |
| Automation | Plugin declarations, Desktop verification, allowlisted cleanup and historical records. Capture the environment only for configured `notify`. | Configurable lifecycle hooks, hook trust writes, execution, input rewrites and payload generation |
| Sessions | Ordinary history, resume, shared config and immutable migrations | External-agent import of configs or sessions, including its UI, RPCs, history APIs, flags and telemetry |
| Clients | Desktop `thread/realtime/*` RPCs, estimated audio durations, themes, Mermaid source and plain-text fallback | TUI voice, Cloud conversations, Dot, Work Pets, inline Mermaid, Windows MXC backend, voice host and WebRTC crates |

Keep declarative `prefix_rule(...)`, `network_rule(...)` and `host_executable(...)` entries, not arbitrary Starlark. Preserve cross-platform PowerShell extraction. Keep the web search, Bubblewrap and V8 crates. Removing managed proxy execution neither bypasses sandboxing nor grants network access.

For Desktop SSH without the TUI, keep the complete Unix headless package intact and point an external `codex` command link at `bin/codex-app-server`. Support `codex app-server daemon` lifecycle commands and `codex app-server proxy` alongside direct stdio startup. Preserve existing daemon selections. A fresh daemon home stages its own copy; an externally selected package can use the same files for both processes.

On Linux, TUI text copy uses OSC 52 with terminal clipboard support and available `wl-copy`, `xclip`, or `xsel` helpers. macOS retains native clipboard access. On Linux, `auto` stores credentials in `auth.json`. Explicit `keyring` still selects the OS keyring. For privileged grants, select explicit file storage rather than relying on automatic fallback from a previous keyring identity.

### Full Access and restricted execution

SEN’s runtime default for new sessions, including local folders without a project, is [Full Access](../codex-rs/utils/approval-presets/src/lib.rs) (`sandbox_mode = "danger-full-access"`, `approval_policy = "never"`). Resolve defaults at runtime without writing shared config or changing protocol defaults. Prioritize startup and interactive latency, CPU, RSS and binary size without sacrificing session durability or recovery.

- Full Access runs commands with the host account’s privileges, subject to OS controls. With `never`, do not prompt for tool execution. Run allowed operations and reject those that still require approval. Keep account verification and requests for user input separate.
- Keep explicit settings, workspace restrictions and project distrust. Restricted profiles retain their approval defaults. Let the destination resolve implicit Full Access on TUI starts and on TUI or CLI forks. Do not send it as an explicit grant.
- Do not infer project trust from the built-in Full Access profile, including when a background task inherits it. Preserve [app-server](../codex-rs/app-server/src/request_processors/thread_processor.rs) trust handling for explicit legacy sandbox overrides.
- Preserve per-command restrictions, saved permissions and narrower worker grants. On cold resume and fork, re-evaluate the saved built-in Full Access profile against the destination because its ID does not distinguish an explicit selection from a default. If a user chat has no saved permission record, for example after a crash during a checkpoint, resolve its permissions from config as for a new chat. For a worker without a record, or a record without a reusable profile, use read-only access unless there is an explicit override. Never silently substitute Full Access if a required sandbox cannot start or saved sandbox paths cannot be reused. Keep Linux Bubblewrap and macOS Seatbelt enforcement separate from the V8 sandbox.
- Check the effective profile on the execution host. With full disk read access, [local reads](../codex-rs/exec-server/src/local_file_system.rs) skip the sandbox helper even if writes are restricted. On Linux, [app-server](../codex-rs/app-server/src/lib.rs) skips the [Bubblewrap probe](../codex-rs/sandboxing/src/bwrap.rs) when its startup profile is Full Access. A later thread selection cannot change that check. A host denial is not an approval request.
- Validate enforcement changes in a working sandbox. Check that prohibited operations fail and permitted ones succeed. Do not weaken host protections or block unrelated Full Access work if that environment is unavailable.

### Catalog-bound model providers

Keep native inference separate from SEN tool execution. Use [provider routing](model-providers.md#catalog-bound-model-providers) and [native runtime rules](model-providers.md#native-model-runtimes) for model selection, credentials, process ownership and transport limits.

Continue interrupted native turns like HTTP turns: automatically after a managed daemon restart, and when Desktop sends an empty turn with trigger `resume_interrupted_task`. Send a short continuation prompt because the runtime owns its transcript. Never resend the original prompt.

### Minimal diagnostics

Do not introduce optional diagnostics or depend on them. Change existing collectors only when necessary. Preserve app config and protocol shapes; report any required collector before removal. Verify affected Desktop flows with the candidate backend.

- Default `diagnostic_log_capture = false`. This startup policy controls Rust stderr/file logs, persistent diagnostics, feedback ring/continuous tags and other opt-in local capture. `RUST_LOG` and `log_dir` cannot override it.
- To opt in, set `diagnostic_log_capture = true` and restart affected processes. Keep existing filters. An explicit `log_dir` also routes SQLite logs unless managed `sqlite_home` overrides it. Pass the policy to the code-mode helper. Inherited helper settings cannot override it. Standalone helpers without user config require explicit opt-in.
- With capture off, omit feedback capture and its tracing layers. Do not open or migrate diagnostic databases or run insertion, pruning, or reclamation workers. Leave historical files unchanged at ordinary startup.
- Allow explicit reads of historical logs and local feedback ZIP export with consent. Thread deletion can remove old diagnostics on demand; never create missing files. Preserve direct warnings, daemon startup and fatal stderr, exit status, protocol events, usage, security checks, history and operational state.
- SEN rejects `feedback/upload` before collection. No Sentry uploads, Statsig, product analytics delivery/dashboard, OTLP exporters, TUI session recorder, unsolicited storage scans or rollout-trace replay. Keep compatibility keys, trace propagation, `otel.metrics_exporter = "none"` and optional manual `runtime_metrics` without a timer or network exporter. Reject unsupported collectors. `doctor` and `debug trace-reduce` report unsupported.

### System certificates on Linux

Linux HTTP clients [reuse decoded system certificates](../codex-rs/http-client/src/native_roots.rs) while the identity, size and timestamps of the certificate files and directories match. Each new client checks this metadata and reloads on a detected change. Do not cache a new result if the metadata cannot be checked or changed within the last two seconds. Configured CA bundles bypass the cache. Keep this optimization Linux-only.

NFS can return stale metadata for a certificate file, directory or symlink target changed on another host. New clients may continue trusting a removed CA until the change becomes visible. The two-second check applies when storing certificates, not when reusing them. Prefer a local system trust store or configure an explicit CA bundle to bypass this cache.

### WebSocket startup and warmup

For new ChatGPT threads on the Codex backend with incremental tools, preconnect while capturing tools. Once startup commits to skipping the empty request, prepare the first turn while its socket connects. Wait for the same worker before compaction or sampling. Keep the startup reasoning-effort baseline after successful preconnect. Instructions and tool declarations arrive with the first prompt. Each child starts its own handshake with its assigned identity and route; never borrow a parent socket.

After the first successful app-server initialization on the default ChatGPT route, check for the account's Apps cache file without decoding it. If absent, allow one stateless, read-only exchange with the built-in legacy Apps service using cached credentials. Stop on auth changes, shutdown or after five seconds. Do not decode the tool list or publish a catalog for an idle server.

Only the first matching client may use the replies. Match account, home, transport, capabilities and authenticated requests. Accept a listing only for the first shared startup fetch and only if the cache is still absent. Fall back to the ordinary request on a mismatch, error or expiry. The thread owns its client, catalog publication and tool calls.

For other automatic WebSocket warmups, including resumes and forks, let an admitted regular turn skip a speculative request before the worker commits to sending it. Reuse the connection and let the first generation establish the request effort if not already pinned. If the worker wins, finish the warmup and reuse its continuation when compatible. Keep explicit warmups, history uploads, runtime authentication, subagent tier selection and HTTP fallback intact. Do not disconnect a pending warmup on cancellation during turn-start callbacks.

### Continue through model capacity failures

Top-level `continue_when_model_at_capacity = true` enables unlimited `ServerOverloaded` retries for ordinary requests and foreground compaction. Children inherit it. False or omission keeps upstream behavior.

- Retry the same model without restarting the task or deliberately replaying completed tools. Keep ordinary retry budgets separate.
- Without server advice, wait 30, 60, 120, 240, then 300 seconds. Cap later local waits at five minutes. Valid `Retry-After` takes precedence, even above five minutes. Include reporting time in its deadline.
- Send structured HTTP 503 overloads directly to this wait. Skip the ordinary short retry burst. Keep other HTTP and non-Responses retry policies.
- Report next delay, attempts, and elapsed capacity wait. Keep cancellation and sampling-input preemption. Do not add periodic redraws or unlimited background-compaction retries.
- Keep other classifications: restricted capacity, Flex, quota, authentication, and invalid requests. Overload codes do not prove recovery. Mislabelled permanent disablement waits until cancellation. Do not classify prose by string matching or promise completion.

### Standalone request audit

- Keep `debug prompt-input`. With `debug prompt-request`, export versioned JSON: effective base instructions, production request, ordered input, full advertised tool definitions, Responses Lite prefixes, and optional output schema.
- Reuse the app-server extension installer and request builder. Keep audit work out of ordinary inference.
- Default to ephemeral. Require `--allow-session-state` for session records or persistent state-backed tools. Setup can opt in within isolated temporary homes. Never dispatch queued input.
- Label the export a fresh standalone debug turn, not a live-session/exact transport capture. Report omissions: history, hooks, input-triggered skill/plugin injections, uncaptured tools, auth-dependent metadata, and server additions.
- Never send inference or claim startup has no network/state effects. Exports can contain sensitive instructions and tool content.

## System1

System1 selects reasoning effort for the next eligible request, not the model, service tier, permissions or saved defaults. It runs in the shared backend, not the TUI. A client must use that backend. See [settings and default descriptions](../codex-rs/config/src/system1.rs) and [runtime eligibility](../codex-rs/core/src/session/system1.rs).

- Opt in under `[system1]` with a selected profile, `features.step_model_switching` and `features.reasoning_effort_override`. Use HTTP for Decisions, not the Responses WebSocket.
- Adapt ordinary roots and spawned children, not internal workers. Use the same selector and limits on all eligible routes. See [native runtime rules](model-providers.md#native-system1-adaptation).
- Keep Ultra/Persistent and manual settings intact. With fewer than two supported choices in bounds, skip adaptation and warmup. Never clamp a manual or fallback effort.

Accept former `[adaptive_reasoning]` config, including deny-only roles, and former rollout fields on resume. Emit only canonical names. Preserve layer precedence across spellings. Reject both tables in one layer. Before canonical writes, rename any old table. Reject conflicting writes without changing the file.

### Preserve the cached prefix

Do not rewrite the prompt or restart a session to change effort. A settings receipt does not prove cache reuse.

- **OpenAI Responses**, including the public API: if the model supports [configuration updates](https://developers.openai.com/api/docs/guides/reasoning#change-reasoning-mid-conversation), keep request effort fixed. Append trusted changes at eligible steps.
- **Fireworks and Together:** disable System1. Changing effort alone caused full cache misses on both. Warn at startup and handoff. Reject activation. Keep manual settings available. Check the active HTTP route, not an unused default.
- **Antigravity (AGY):** disable System1, including the choice at conversation start. In every measured run, the first switch to an effort missed the prompt cache and re-read the whole conversation uncached. Warn at startup and handoff. Reject activation. Keep manual settings available. See the [measurements and conditions for revisiting this](model-providers.md#why-system1-is-disabled-on-antigravity).
- **Other HTTP routes:** select once per context window. Keep this effort through turns, resume and compaction. Select again after successful compaction. Do not let speculative warmup select before the task arrives.

Save the sampled effort and baseline separately from preferences. A manual selection takes precedence, even if the user reselects the same value before restart. Compact the old prefix at its original effort.

### Profiles and limits

| Setting | Default | Validation |
| --- | --- | --- |
| `enabled` | `false` | Opt-in only |
| `profile` | Absent | Select a built-in or configured profile before enabling |
| `profiles.<name>` | No overrides | Explicit `protocol` (`openai` or `typesafe`), ASCII identifier `api_key_env`; optional full `endpoint` URL |
| `profiles.<name>.model` | `jev-1.16.0` for TypeSafe; required for OpenAI | Nonblank when specified |
| `profiles.<name>.include_images` | `false` | Allow current-turn user images at this endpoint |
| `min_effort` / `max_effort` | `"low"` / `"max"` | Ordinary levels; `min_effort <= max_effort` |
| `decision_timeout_ms` | `1000` | 1–5000 ms |
| `max_context_bytes` | `8192` | 128–32768 UTF-8 bytes across all Decisions input items |
| `update_on` | `["turn_start", "tool_result"]` | Only these triggers |
| `decision_every_n_turns` / `decision_every_n_steps` | `1` / `"adaptive"` | Positive integers; the step interval also accepts `"adaptive"`. See [cadence rules](#space-decision-calls-by-turn-and-step). |
| `low_effort_description` / `medium_effort_description` / `high_effort_description` / `xhigh_effort_description` / `max_effort_description` | Built-in descriptions | Nonblank; at most 4096 UTF-8 bytes each |
| `rubric_instructions` | Built-in rubric | Nonblank; at most 4096 UTF-8 bytes |

Built-in profiles need no profile table:

| `system1.profile` | Protocol | Model | Key variable |
| --- | --- | --- | --- |
| `jev` | `typesafe` | `jev-1.16.0` | `JEV_API_KEY` |
| `decision_api` | `openai` | `gpt-6-luna` | `OPENAI_API_KEY` |

- A custom profile replaces a same-named built-in entirely. Validate all profiles. Accept `backend` as an alias, never alongside `protocol`. Selection is optional only when disabled. Never infer a connection or fall back on an unknown name.
- On first use, fix profile, protocol, endpoint, image permission and model for the session, even on failed credential lookup. Missing credentials can be retried; an initialized client retains its credentials. No automatic failover or adapter retries.
- Default to the protocol’s official endpoint. A custom endpoint receives credentials and bounded conversation evidence. Use the full URL as supplied. Require HTTPS except on loopback; reject embedded credentials and fragments. Reject blank URLs at validation and malformed destinations at construction. Read only the selected environment variable, never main-model authentication. Do not log keys, endpoints, evidence or attachments.

### Effort selection

Use the executing model ID for execution, history and selector input. For shared policy, remove the runtime prefix and optional `claude-` prefix.

1. For each field, use the full ID, then the shared ID, then one family. Match either ID, case-sensitive. One `*` matches zero or more characters. Prefer the most literal UTF-8 bytes, then lexical order. Example: `opus-*` covers Claude Code and Cursor. Reject empty keys, whitespace, controls and multiple wildcards.
2. Check configured bounds first. A model or family minimum replaces the tier minimum. The tier minimum replaces the global minimum. Role limits replace global bounds but cannot widen model or tier limits. Apply the role rubric last.
3. Filter unsupported levels. For Astra and Sol, offer Max only on the first step of a user-initiated root turn. After an increase to Max, check the next eligible step regardless of the interval or quiet waits. Apply policy edits next turn.

#### Capability tiers

Use [one family table](../codex-rs/core/src/session/system1_tier.rs) across versions and routes. These limits do not change manual effort or catalog defaults.

| Tier | Families | Minimum |
| --- | --- | --- |
| Frontier | Astra, Sol, Opus, Fable, Neon | Low |
| Workhorse | Sonnet, all unlisted families | Medium |
| Cost-effective | Terra, Haiku, Luna | High |

Use one rubric with tier-specific effort descriptions. Use custom descriptions first and general descriptions below the tier minimum. Keep `none` and `minimal` fixed. Use `rubric_instructions` verbatim instead of the built-in rubric if set.

Give the selector the JSON-quoted model ID and description (up to 1,024 UTF-8 bytes, or `unavailable`), `task_baseline_effort` (task setting or catalog default) and `last_effort` (previous ordinary step this turn). Use `unspecified` for missing efforts. Judge the next response only. Steering needs no extra decision. Keep selector instructions and results out of the conversation.

### Evidence and privacy

- Prioritize this turn’s latest genuine user message and a distinct original task, then recent assistant, tool and user evidence, newest first. Do not duplicate prompts, borrow another turn’s task, treat assignments as corrections or include injected instructions, compaction output, encrypted reasoning or call arguments.
- Treat model-requested `get_additional_context` results like other tool evidence, including content the model emits through Code Mode. The configured Decisions endpoint may receive excerpts. Do not separately inject the store, its index or eager client context.
- Preserve both ends of long text and count truncation markers. Share space without shortening a fitting tool result. Use only a supplied name or the immediately preceding matching call. An invocation success flag is not an exit code or proof of completion.
- Byte caps are not token limits. Bound them separately from the evidence and baseline prefix. Split evidence into ordered chunks of at most 8,192 UTF-8 bytes, preferring line breaks. Use OpenAI messages or TypeSafe state strings; keep a single string for one TypeSafe chunk. Keep individual items below 10K tokens.
- Only a profile’s explicit `include_images` allows current-turn user attachments at that endpoint. Inspect a bounded 128–512 history/input items and 32–128 parts according to budget. Do not fetch remote URLs or send file IDs, prior attachments or tool images. Skip image-only decisions without an eligible image. Preserve main-model input.
- Send only the first successfully sanitized inline PNG/JPEG, including resolved local images. Limit candidates to 8 MiB aggregate and the encoded URL to 4 MiB outside the text budget. Strip metadata, resize and pad JEV images without stretching (280–1568 px). Use OpenAI low detail or TypeSafe’s experimental multipart format. Keep the deadline; images can increase cost and timeouts.

### Claude Code step activation

Use the shared selector at turn start and after foreground [tool batches](https://code.claude.com/docs/en/hooks#posttoolbatch). Require `per_turn_effort_active` after the first prompt and `interrupt_send_now_v1` during a turn. Exclude native agents and background work. Do not restart the process or replay tools.

[Tool results alone do not activate a change](https://platform.claude.com/docs/en/build-with-claude/effort-per-message#when-the-new-level-starts). Only on a change, apply and confirm `effortLevel`. Queue one UUID-tracked [completion notice](../codex-rs/ext/external-runtime/src/claude_batch.rs) before releasing the hook. The native transcript shows it as queued user input. Keep it out of SEN history, steering and decision evidence.

On CLI updates, check actual request effort and cache reads in both directions. Compare with same-effort steps. Settings receipts are not proof.

### Execution and recovery

- Ingest tasks and steering before checking cadence, triggers and recovery. Render evidence before client setup. Await the decision and validation in the turn task. Publish only within the original deadline and never wait for a busy publication permit. Capture immutable step settings. New evidence invalidates pending decisions, not applied settings. Reject stale results after cancellation, replacement, settings changes, shutdown or timeout.
- Skip warmup when `update_on` is empty. Eligible non-native sessions send one potentially billable synthetic low/medium warmup with minimal instructions, a pooled client and a three-second deadline. Discard its answer; abort and join at shutdown. No retries or periodic pings.
- Preserve request-effort pinning and append-only updates. In request projection, omit effort updates without harness provenance and retain only the last complete envelope per adjacent run. Messages, reasoning, tool declarations and results separate runs. Apply to filtered forks and replayed checkpoints without rewriting history. Let incremental checks decide whether to send full input; do not force a reset.

#### Space decision calls by turn and step

A step is an ordinary model request, not a tool call. Turns 1, 1 + N, 1 + 2N, ... are selected. The default step policy, `"adaptive"`, starts at interval 1, uses interval 2 after three matching accepted choices, and uses interval 4 after four matching accepted choices of Medium or higher. At Low or below, the interval stays at 2 once the streak reaches three. With no other skips or resets, decisions occur at steps 1, 2, 3, 5, 9, ... at Medium or higher and 1, 2, 3, 5, 7, ... at Low or below. A changed effort starts a streak of one. Reset on steering, manual settings or mode changes, observed failures, and recovery. Observed failures include nested shell errors and Code Mode script errors or termination. Unknown results use normal spacing, so adaptive cadence can skip up to three steps before reassessment is due. Reset step spacing each turn, not recovery. Set a positive integer N for fixed spacing, or `1` to check every eligible step.

- After an accepted adaptive decision, keep the effort and streak when **all** direct results since that decision are quiet: empty Code Mode yields, silent running commands or empty terminal polls, agent timeouts, unchanged SEN thread timeouts, or uninterrupted sleeps. Count the outer cell, not its nested calls. Mixed or unknown results use normal cadence. Steering, failures, settings changes, and recovery take precedence. The main model still runs and counts as a step.
- In selected turns, the first eligible step is due. After a current decision is accepted at step S, the next due step is S + N. This includes unchanged effort. With `decision_every_n_steps = 2`, decide before steps 1, 3, 5, ... when eligible and successful.
- Due steps must pass `update_on` and eligibility checks. Ineligible, failed, cancelled, or superseded decisions do not advance spacing. Retry at a later eligible step when recovery permits, with fresh bounded evidence.
- Retain effective effort between decisions and across skipped turns except on current main-step decision failure. Restore the latest trusted configured/manual baseline for the next request and during cooldown or blocked recovery. If unset, use the model default. Never use an adaptive selection as baseline. Role bounds restrict choices, not configured/manual fallback. Preserve effort for unsupported models or efforts, Ultra/Persistent, cancellation, and warmup-only failure. Never stop the main step on Decisions failure.
- Keep per-agent recovery across turns. Transient failures start a one-second cooldown. Consecutive failures double it up to 30 seconds. After expiry, probe at the next due eligible step. Cooldown skips do not extend it. Do not sleep the main turn or add background recovery timers.
- Missing or invalid credentials, invalid requests, rejected settings, and HTTP 4xx except 408/429 block Decisions until explicit off/on. Off/on resets recovery and makes the next eligible step due, even in a normally skipped turn. It does not clear health or reload initialized credentials. Restart to change cached credentials. Missing credentials are not cached. Set them in the backend environment and retry off/on. Retry HTTP credential failures with the same client.
- Only a current main decision that passes acceptance guards clears health and resets recovery, even if effort is unchanged. Warmup errors affect health without arming main-step fallback. Warmup timeout leaves failure count, cooldown, and blocked state unchanged. Other warmup errors use normal recovery. Warmup success, cancellation, and supersession neither clear health nor anchor spacing.
- Children inherit cadence config, not counters or recovery. Count ordinary turns at start, before setup, including setup failures and cancellations. Do not recount continuations. Exclude warmup, compaction, and transport retries from ordinary steps and separate turns.
- Counters and recovery are runtime-only. Resume, restart, and eviction reset turn numbering to 1. Do not rewrite history. Larger intervals reduce decision frequency, not necessarily runtime, and can retain unsuitable effort. Measure before claiming speedups.

### Runtime status and diagnostics

- `/system1` toggles live mode only. Manual changes invalidate pending decisions and refresh the relevant baseline without disabling mode or changing captured requests. Children copy mode once, not subsequent toggles, health or counters. Preserve child mode through live eviction/reload, not backend restart. Keep assignments separate from mailbox updates. For encrypted assignments without a readable task retain effort; never guess or send ciphertext.
- Send mode revision and health at attachment, transitions and live child reload; ignore stale revisions. Report errors regardless of diagnostics. Display effort alone when off, `·auto` when healthy, `·err` on error. Use baseline before capture. Send transient `turn/reasoningEffortUpdated` before eligible requests including fallbacks. Restore captured effort by turn on view switches; clear on new turns and manual changes. Do not persist these notifications. Save the effort in use in the turn record, then the chosen settings, including when no effort update enters history.
- `/system1 status` reads mode, effort, health, session-fixed profile/protocol/model and client initialization without resolving credentials, sending requests or waking threads. Distinguish unresolved from initialized and initialized from successful. Show only loaded runtime totals: completed decisions, setup failures, changes per accepted decision and wall time including preparation. Count unchanged acceptances; omit warmup, skips, incomplete tasks and unavailable rates. Separate children. Reset on unload/restart. Never infer costs, savings or rates from rollouts.
- Warn in yellow on a new failure episode or category, including fallback effort and known cooldown or blocked state. Preserve typed HTTP and bounded transport classifications, legacy events and warmup deadline reporting. Never expose raw errors. Trace only non-sensitive timing, backend and model data.

With `diagnostic_log_capture = true`, append sanitized credential failure, API outcome, and acceptance metadata to each session's `decision.jsonl`. Do not log evidence, rubric, bodies, or authentication headers. With capture off, create no file or writer. Bound buffers and storage. Never wait for disk on the decision path. Report dropped records and writer failures separately. Crashes can leave attempts without end records.

Report latency and fallbacks without sensitive input. Deadlines bound result eligibility and local publication, not API latency. Preserved prefixes do not guarantee cache hits. Verify live update order and backend acceptance with isolated, cost-limited real binaries before making claims.

## Context and tools

### Experimental deferred context

Default `features.additional_context_getter` to true in SEN. Keep upstream’s development stage and switch; set it to false for eager delivery. On SEN-managed turns keep application entries, task sources (including automation and goal objectives), and model-selected `injected_additional_context_keys` eager. Missing or empty lists add no model exceptions. For remaining untrusted client entries, spend up to 2,048 estimated bytes in stable key order on entries up to 512 estimated UTF-8 bytes each, including names and framing. Use the saved history output limit for named outputs. If adding otherwise clipped small entries would overflow the index, restore their eager delivery (subject to normal truncation) and retry the complete index once. Defer the rest. This avoids a separate inference round for a small value without admitting an unbounded collection. Keep built-in sections and native runtime input eager. Select only from submitted client maps; do not scan step sections for deferral.

- Publish a complete local [key index](../codex-rs/core/src/context/world_state/deferred_world_state_keys.rs) only with a discoverable [getter](../codex-rs/core/src/tools/handlers/get_additional_context.rs). Name the local getter alongside the indexed keys. Check nested Code Mode or namespaced tool search on the actual route. Fall back to ordinary eager rendering for inaccessible routes, index collisions or oversized indexes. Keep the original string for local lookup and recovery so Code Mode can select a slice before emitting output. Eager rendering and model-visible tool results still have their existing limits; large direct results can truncate.
- On SEN-managed threads, a delivered client map replaces the active submission. Omission or null preserves it across turns; `{}` clears it without rewriting recorded history. Keep original values, kinds and names in the thread’s local world-state checkpoint across compaction and resume, independently of eager or deferred delivery. Never promote legacy turn-scoped checkpoints to thread submissions. Extension inputs, including automatic goal continuations, do not replace the client map.
- State the lifetime rule when client context becomes active. Announce client removals once, before replacement entries, in both eager and hybrid delivery. Compare submissions, not delivery routes. For a clear, changed output name or trust kind, ambiguous names or an oversized removal list, invalidate the previous client view and render any surviving entries and index anew. Keep the index stable across eager-only edits. Invalidate previous reads when a deferred value changes under the same key, even if the list of keys is unchanged. Retire a previously advertised index once when its last key becomes eager or disappears, unless reset already invalidated it. Do not pin the notice as active context or rewrite history.
- Select against the effective turn route and model, including after switches. An index fallback affects only that submission. Record drained steers without waiting for tool discovery; reconcile the view before sampling. Give context-only openers the same first sample as text. When several maps reach one sample, render superseded maps eagerly beside their requests. Only the last map can be retrieved. When deferred keys differ from their eager output names, associate both in the index while keeping lookup by original key. Full-history agents independently select from the inherited submission; fresh agents start without it. Forks that inherit history without a submission retire the inherited active view and pins.
- The byte allowance is a cost heuristic, not a token guarantee. Compare [aggregate eligible volume](../codex-rs/otel/README.md#additional-context-volume-diagnostics), task success, total tokens including cache and retrieval, latency, RSS and binary size before broadening eligibility.

### Opt-in per-environment context

Keep upstream `per_environment_context` disabled by default. When enabled, it groups permissions and workspace details by environment. It appends scoped changes instead of rewriting saved history. Preserve upstream formatting and limits.

### Desktop app-context filtering

`app_context_filter` defaults to `[]`. On start, resume and fork, [filter](../codex-rs/app-server/src/request_processors/app_context_filter.rs) only exact `###` sections outside code fences in `<app-context>` blocks headed `# Codex desktop context`. Preserve unknown sections, surrounding instructions, per-turn context and saved history. Use a fresh chat after changes.

### Context budget and compaction

- Default `features.token_budget`, `features.context_management.experimental_mode` and `features.token_budget.use_history_notes_extension` to true, subject to managed restrictions. Do not warn about these defaults or the native Board. Catalog settings can tune reminders, not activate storage.
- Follow upstream when `token_budget` is enabled. Expose `get_context_remaining` and `new_context`. Use a fresh window without a summary for explicit resets. On SEN-managed HTTP routes, manual compaction and automatic limits use the same reset. Do not start or install background summaries, apply summary-only post-turn thresholds or fall back to summarization. Only budget-off sessions use upstream summary compaction.
- Require a current saved note before a reset. Current means that it covers the latest work in this window. Refuse `new_context` without one and tell the agent to save first. For a manual reset, have the agent save, then reset. Reset directly if the model has no room left for the save. At the automatic limit, ask for the save first and use the room between SEN's window and the model's maximum. Reset without a note only if saving fails or the model's maximum is near, and keep the active request. Saving fails after two unanswered requests in one turn, plus one more if the agent read a note, or after two turns that asked and ended without a save. Derive the turn count from saved history so that it survives a resume. Do not require a read or proof of recovery to continue. Preserve history and offer recovery tools. Surface reset and persistence failures to the client as turn errors. Recheck the note when a requested reset runs, because work can finish after the request. Before admitting HTTP prompts, include all pending input in the limit estimate, with the estimator that history uses. A reminder for the old window must not suppress a hard-limit reset.
- On automatic mid-turn and agent-requested resets, retain the active user request or delegated assignment and recent steers as context, not as new submissions. Reserve space for the original task before later steers. Bound this carryover to a quarter of the usable window (at most 64,000 estimated tokens); warn about possible truncation and prior actions. If mail starts the turn, retain the message that woke it, including a result already recorded before the first sample. Do not copy previous turns, tool exchanges or unrelated mail as task input. Honor explicit retention policy. Manual resets do not automatically carry the task.
- When the user returns to a main chat after a long idle period, replace a large context before the next request. By then the prompt cache has usually expired. Require a note in this window and at most 64,000 estimated tokens of conversation since it, or one task-boundary interval if that is smaller. Carry that conversation as one quoted transcript, not as new submissions. Do nothing while the user is away. Restore the last turn's end time from saved history after a restart. `idle_reset_secs` (default 7200, 0 disables) and `idle_reset_min_tokens` (default 250000) tune it.
- SEN chats always have local plaintext Memento (`memo` and `recall`). While the token budget is on, ignore `tools.history = false`, `tools.notes.enabled = false` and `use_history_notes_extension = false`, and warn at startup. Only internal isolated sessions and helper requests that turn the token budget off run without them. Temporary chats have the tools but keep notes only in memory. If the notes store cannot open, resets work without a note. Default `recent` to `names` with notes enabled and `none` otherwise. Keep `content` opt-in and send note text only as Responses tool output; other wire formats and native runtimes list names. Do not request provider ingestion, hosted notes or MCP hints. Notes and retrieved text can enter inference requests and rollouts.
- For Claude, Cursor and Antigravity, use `direct_tool` for reset, notes and recall. After the native turn drains and accounting finishes, retire its conversation, install SEN’s no-summary window and continue the task with a fresh provider session. Do not resubmit completed turns or rerun tools. Native manual compaction is unsupported. Omit the reset tool and reset reminders for temporary native chats because they cannot reopen a provider conversation. With the token budget enabled, use the same durable reset automatically at safe native boundaries. Check the last request’s input before the next prompt, not accumulated spending. Use the same reset point as HTTP routes: 90% of the effective window, or a lower positive `model_auto_compact_token_limit`. Ask for the note first there too. After an automatic or agent reset inside a task, refuse the first direct tool call once if it is not a `memo` call, on every route, so the agent reads its note instead of restarting. A changed window applies to an existing Claude conversation at its next reset. Do not send an extra prompt just because a completed turn crossed the threshold.
- Disable Claude’s native summarizer for saved chats with rollover enabled. Also check at safe foreground tool batches, independently of System1. Antigravity and Cursor can compact inside a single provider turn. Report observed native compaction, invalidate stale usage and rearm reminders without claiming a SEN reset. Do not retry an overflow by summarizing or replaying operations. The Claude process owner must reject retirement if a continuation is waiting or activity has advanced beyond the recorded generation. Do not install a fresh window after an uncertain drain. Reject unsupported Antigravity attachments before rotating, including queued input.
- Record native reminders immediately before submission, as HTTP reminders are, and never replay them. The record is not a receipt: a launch cancelled before the send can leave an undelivered reminder. Advise an orderly Memento reset before the next long step, not repeated saves instead of reset.
- In Claude, use measured main-request input and the pinned launch target for reminders and rollover before the first result verifies capacity. Keep reported headroom independent. Report the native boundary and restore the latest admitted AGENTS.md snapshot through the root compaction hook. If that snapshot is empty, explicitly revoke earlier instructions, including any in a native summary. Do not inject a new user message or replay history.
- Report native headroom against the latest verified request and matching effective window, not cumulative spend. Return unknown without a usable sample. Root chats use the catalog window unless explicitly configured. See [provider details](model-providers.md#external-runtime-boundary).
- With token budget, local notes, recall and `new_context` available, send a cost reminder once per window when active context reaches top-level `context_cost_reminder_tokens` (default 256,000; 0 disables), using verified native usage for native runtimes. Skip it when a rollover would discard it or a headroom reminder or fallback is due or has already been sent; it does not consume either warning.
- With token budget, local notes, recall and `new_context` available, send a task-boundary reminder each time active context reaches another multiple of top-level `task_boundary_reminder_tokens` (default 128,000; 0 disables). A jump over several multiples sends one. Ask for a checkpoint if missing or stale and a fresh window when switching focus or finishing part of the work. It is advice, never a gate. It uses the same usage source and skip rules as the cost reminder, but is independent of it. If both are due, send only the cost reminder, which gives the same advice.
- Give every fork its own window ID, live and on cold resume. If the last hint the model saw names another window, append a new hint. Unlike upstream, do not rewrite inherited hints: that breaks the cached prefix. Keep older root forks readable when their first checkpoint names the source window.
- Do not carry reset requests across executions or windows. Require resume if reset persistence is uncertain.

Store virtual note files in `asm_notes/asm_notes_1.sqlite` under the host SQLite home by root session and owning thread. Keep ephemeral notes in memory. Keep the board and automatic memory independent. Read owned original text from rollouts, not transcript projections. Exclude encrypted reasoning and recovery calls. Allow explicit reads of named peers’ saved notes and history within the same session, including after shutdown or cold resume, without waking them. Reject ambiguous peer paths. Cross-agent writes and appends require an active target turn. Keep independent forks isolated and remove notes on permanent thread deletion.

When local notes, recall and native Board tools are available together, include routing guidance in each fresh window. Keep Board posts actionable without access to notes. Do not copy note paths or contents to the Board. Cite full Board message IDs in checkpoints and supporting notes so peers in the same session can find evidence by ID. Keep thread IDs for follow-up discussion. Do not replay Board traffic or wake peers on reset.

Keep upstream async and post-turn compaction off by default. Do not add separate thresholds for subagents. Use the captured step’s model and budget for window status, reminders and compaction. Before a mid-turn switch to a smaller window, handle any required rollover before draining new input.

### Automatic memory

- Keep automatic extraction and consolidation in V2. Write `memories_v2/memory_summary.md`, but do not inject it or a memory developer block into agent prompts. Expose read-only memory tools by default when memory use is enabled; explicit `dedicated_tools = false` still opts out.
- Do not expose ad-hoc note writing. Leave legacy notes on disk and exclude their directory from consolidation inputs. Ignore obsolete `[memories]` `version` and `dual_write` settings without migrating or deleting V1 files or rewriting saved chats. Explicit memory reset operates on the active V2 store.

Optional `[memories] extract_reasoning_effort`/`consolidation_reasoning_effort` use the existing effort type. Defaults: `low`/`medium`, independent of parent. Keep models and other memory behavior.

### Defer built-ins in Code Mode Only

Default `code_mode`, `code_mode_only`, `code_mode_tool_search`, `code_mode_prewarm`, `code_mode_only_strict_3p_tools` and `defer_image_generation` to true. Keep their upstream development stage. Default `features.multi_agent_v2.non_code_mode_only` to false so enabled agent tools follow the tool mode. Do not enable agents or the board as a side effect.

Keep model catalog overrides. Without a catalog override, `code_mode_only = false` selects mixed mode. Setting `code_mode = false` alone opts out of both modes; explicit `code_mode_only = true` still requires Code Mode.

When `code_mode_tool_search` provides nested ranked search in Code Mode Only, defer the agent board, agent management (`spawn_agent`, `list_agents`, `followup_task`, `wait_agent`, `interrupt_agent` or `stop_agent`), standalone web search and the three MCP resource helpers. Keep brief routing hints on `tool_search`. Return the effective namespaced declarations, including catalog overrides, through search and `ALL_TOOLS`. Keep execution, approval, storage and tool enablement unchanged.

For SEN-managed Code Mode Only, project winning standard nested tools into inline callable signatures: the context getter, deferred agent list/spawn/follow-up/wait, patch, shell, stdin, headroom and ranked search. Use the existing schema renderer and effective bindings; keep required arguments, constraints, configured waits and platform guidance. Preserve custom contracts and rich permission schemas. Keep complete nested definitions in `ALL_TOOLS` and full deferred results in search. Use the same entry for initial and incremental delivery. Read needed indexed keys together with independent work in one cell; reuse reads only while the same index remains current.

Keep Memento direct-only for recovery. Cap `memo.read_file` and `recall.read_item` results at 24,000 serialized bytes, and lists and searches at 8,000, within the caller’s output budget. Keep shared path, peer and pagination rules at namespace scope and concise defaults on operations for flattened providers; preserve types, field names, limits, offset semantics and model overrides. Do not duplicate its schemas inside Code Mode.

Measure the serialized tools array (including Responses Lite `additional_tools`), not registry objects. Use these o200k review budgets on the read-only Linux Terra 6.1 CLI fixture with agents, Memento and no connectors. Count nested entries as decoded text, direct tools and namespaces as compact wire JSON. Budgets overlap. Never truncate contracts to fit. Compare complete tool cost, successful work and retrieval-only rounds separately.

| Surface | Review budget (tokens) |
| --- | --- |
| Agent list / follow-up / spawn / context getter | 50 / 45 / 135 / 70; 300 combined |
| Shell / stdin / search / patch / headroom | 300 / 240 / 130 / 35 / 35 |
| Recall items / windows / read / search | 190 / 90 / 120 / 265 |
| Memo append / list / read / search / write | 75 / 115 / 145 / 130 / 75 |
| Memento namespaces combined / whole tools array | 1,350 / 5,000 |

Respect direct-only and excluded namespaces. Do not displace a client search tool to defer built-ins. Keep direct and mixed modes, hosted web search, messaging, other waits and other built-ins unchanged.

Describe `mcp__codex_tui` as managing Codex threads. Mention worktrees only when the TUI serves those tools.

Keep a fresh JavaScript context per `exec` even when the [runtime](../codex-rs/code-mode-protocol/src/description.rs) reuses the underlying isolate. A shared Code Mode host does not imply shared cell state. Preserve tool routing and session isolation across yielding, cancellation and reuse.

### MCP resource tools

Top-level `mcp_resource_tools_enabled` defaults to `true`. False removes `list_mcp_resources`, `list_mcp_resource_templates`, and `read_mcp_resource` registration, calls, and declarations from direct tools, Code Mode, and `ALL_TOOLS`. True keeps existing registration conditions. Keep MCP connections, other server tools, apps/plugins, and the shared TypeScript preamble independent. Apply at config load. Do not add live reload or rewrite history.

### Web search copyright instruction visibility

Top-level `include_web_search_copyright_compliance` defaults to `true`. False removes only terminal Copyright compliance from local `web.run` descriptions. Keep preceding quotation/word limits, arguments, execution, search modes, history, hosted `web_search` instructions, and model safeguards. If the subsection changes or is not terminal, warn and keep the full description. Apply to standalone cached/indexed/live modes.

### Skill invocation policy

An explicit `policy.allow_implicit_invocation` in a skill’s `agents/openai.yaml` wins. Otherwise, `disable-model-invocation: true` in `SKILL.md` frontmatter hides the skill from the automatic model catalog while preserving explicit invocation. A missing flag retains automatic visibility.

### Role-scoped skill visibility

Optional `allowed_agent_roles` in `[[skills.config]]` limits normal catalog visibility and selection to listed child roles. Example: `name = "review"`, `enabled = true`, `allowed_agent_roles = ["reviewer"]`.

- Match the current child's explicit role, not its ancestor or the displayed TUI view. Omit to retain visibility; `[]` hides matching skills from all roles.
- Root, ordinary Side, saved user forks, and unnamed/nonmatching children do not match. Reviewer children match in fresh or V2 full-history context. Resume restores their role.
- Preserve parent enablement and permissions. Role overrides only deny: they cannot re-enable skills. Scope restrictions survive enables through another matching selector.
- Share local snapshots for identical effective visibility. Do not key by task, thread, or raw role. Apply scope in config-aware and cwd caches. Keep stable prompt lists, append-only availability updates, and existing context budgets.
- Restrict only visibility, not access or filesystem/script/sandbox/network/approval permissions. History can retain old lists or skill content already read. Never scrub history.

### Shell snapshots

Use only `shell_snapshot_v2`, on by default. It keeps the login environment in executor memory and covers Unix shells in the selected working directory. On the local machine, a chat and its subagents share one capture. Its startup files do not see `CODEX_THREAD_ID` or `CODEX_PERMISSION_PROFILE`; each command still receives its own. Remote executors and credential-protected captures are not shared. Other commands, including `!` commands, use normal login startup.

SEN removed v1 because it wrote the login environment, including API keys, to plain-text files in `$CODEX_HOME/shell_snapshots`. Keep `shell_snapshot` as a removed feature: accept the key but ignore it. In syncs, drop upstream changes to `core/src/shell_snapshot*.rs`, v1 snapshot tasks and caches, and command wrapping that sources a snapshot file. Keep `shell-command/src/shell_snapshot*.rs`, which v2 uses.

### Background terminal waits

Include orchestration and patch-literal safety guidance in Code Mode `exec` after the built-in or catalog description. Distinguish results needed together from those that can trigger immediate follow-up or require model judgment.

Code Mode `exec` and `wait` share `features.code_mode.default_exec_yield_time_ms` (30 seconds by default). Keep explicit per-call limits, native bridge caps and terminal tool defaults separate.

Native runtimes must pass `yield_time_ms` to `exec`. Keep limits and defaults out of the native descriptions. The bridge records the value as the script's `@exec` pragma; an explicit pragma wins. Keep `wait` for scripts that outlive the limit, yield on their own or are interrupted. Inside native `exec`, let an explicit non-TTY `exec_command` wait run up to `background_terminal_max_timeout`, and build the described limit from that setting. Keep the shorter cap for TTY commands and other models. When a native model terminates a cell, also stop the commands that cell is waiting on; leave its other commands running.

Top-level `background_terminal_min_timeout`/`background_terminal_max_timeout` use milliseconds; defaults 30000/1800000. Leave the minimum out of packaged defaults so that a shorter configured maximum can lower it. Reject zero/reversed/unrepresentable bounds. Default empty `write_stdin` polls to 120 seconds when `yield_time_ms` is omitted. Clamp both default and explicit waits to the configured bounds. Show bounds in descriptions and finish early on exit. Keep nonempty writes and explicit Code Mode outer `exec`/`wait` limits. Exit alone does not resume idle model turns.

Explain early return on exit in terminal tool descriptions. Encourage independent work before one long completion wait, reserving short polls for interaction or decisions that depend on progress. Include this guidance in changed command-session context only when polling is available and a running session is not in use. Keep the model's choice of timeout and existing bounds. In the compact native `exec` description, tell models to await long commands directly rather than detach them and poll logs.

When an implicit Code Mode `exec` or `wait` timer yields without output during an explicit non-TTY resumable `exec_command` wait, an empty `write_stdin` poll or a V2 `agents.wait_agent` call, keep the same tool call pending. Reuse ordinary `wait` on the same cell while those collectors run. Only the terminal or agent wait enforces its deadline. Preserve partial output, explicit yields (including those between observations), interruption, cancellation and native bridge limits. Do not restart work or wait on unrelated later calls. Check both productive overlap and final result delivery, not only model request counts.

V2 `wait_agent` reports pending agent messages and steering without consuming them. When one cell waits again before they are taken, hold the repeated report until new input arrives, for 1 second at first and then twice as long each time, up to 30 seconds or the wait's own timeout. Then check the pending input again, so new steering is reported as such. Do not always block for the whole timeout: an agent's status can change after its last message.

Benchmark round trips offline from existing session rollouts. Count `token_usage_record` entries per turn as responses with reported usage, not transport attempts. Use tool calls, results and timestamps to distinguish model-driven polling from waits inside a Code Mode cell.

### Wait and sleep intent reminders

Require `reason` for `clock.sleep`, V2 `agents.wait_agent`, Code Mode `wait`, Desktop `codex_app.wait_threads`, SEN TUI `wait_threads` including MCP, and empty `write_stdin` polls. Do not change nonempty input. Trim reasons. Reject more than 500 characters. Always name the tool in continuation guidance. Omit only the context line for empty reasons. JSON-quote other reasons outside tool output and truncation limits.

- On user interruption, prompt the model to understand intent. A status question alone does not stop work. If work remains, give commentary and call the named wait with current valid arguments. Use neutral guidance for other unidentified returns.
- When new input yields Code Mode `exec` or `wait`, name the cell and tell the model to collect it with `wait` if the task continues. A clean native response ending with uncollected cells emits a warning. Revoke their tool authority and terminate live JavaScript without restarting it or waiting for the underlying work to finish. Check at most eight yielded cells for already-buffered completions (up to 1 MiB each); stop the others. Leave qualifying completions with their ordinary Code Mode cells until the next native Code Mode response ends. Do not retain results when there are additional permission grants. Retrieve them through normal `wait` in the same live native session, window, model, environment, and permission scope. This does not save partial output from scripts stopped during cleanup. Report known terminal session IDs without guessing their current status. Do not retain new results on stop, context reset, or provider failure.
- Keep children, cells, processes, and collected output. Do not prompt resumption after explicit stop. Reminders do not guarantee resumption or automatic waits.
- Use `instant_interrupt` for Code Mode, terminal polls, and thread waits. Yield only the outer `exec` or `wait` and leave nested calls running, except Desktop thread waits, which get one interrupt per observation outside native runtimes. For Claude, yield once SEN submits the message. When off, wait normally. Load skills and capabilities selected mid-turn on every provider except Cursor. Send each message only with its own instructions. On Antigravity, load a selection only when its message is next, so it cannot delay earlier input. Attach same-cell continuation guidance only when the callback carries the steer without a defer notice; leave script output unchanged. Interrupted thread waits cancel only observation and return `interrupted: true` without snapshots.
- For MCP, cancel early only marked `codex_tui.wait_threads`. Keep its input and result envelope. Do not persist reminders or change app-server schemas. Apply schema changes after catalog overrides.
- For Desktop thread waits, require `reason` only in the model-facing schema. Strip it before dispatch. Keep guidance separate from the client message. Do not change the client result or saved dynamic tool item.
- In Code Mode, append one Desktop thread-wait reminder after script output truncation, even when JavaScript filters the result. Combine it with the outer wait reason. On yield, collect the running cell first. On completion, check remaining targets. Do not treat empty polls as completion. Use the current observation for interruption, not the step that launched the cell. Keep pending reasons across yields and retire completed reasons after delivery. Keep at most eight distinct reasons per cell and display at most 500 characters of nested reasons per observation. Budget 512 bytes for escaped Desktop reason text per reminder, outer reason first. Mark shortening with an ellipsis. Keep guidance and confirmed IDs. Apply the history budget to the result before adding the reminder. Do not retain target snapshots.
- Name up to eight pending thread IDs only for requested targets with a matching active poll, no attention flags and an in-progress latest turn. Use the specified host when present. A wake can return only the finished target. Do not infer the status of missing or failed targets or make extra requests.
- Exclude environment readiness, other Desktop tools, and initial command execution.

## Agents and history

Discover persistent user sessions across clients. Keep the creation client as metadata, not a visibility gate. Use the same default for listing, search and resume. Preserve explicit source filters, account and provider scope, archives, attached chats and agent hierarchy. Never relabel saved threads or change the Desktop wire format for discovery.

### Retired multi-agent V1 execution

- Retain V1 config and version decoding, collaboration events, canonical rollouts, projections and transcript readers. Do not restore V1 registrations, schemas, handlers or close/resume adapters. A V1 session exposes no V1 tools.
- Default new sessions to the [V2 runtime](../codex-rs/protocol/src/protocol.rs) and local Board. Honor the catalog’s version selection; V2 and V3 share the runtime but retain distinct behavior. Default to the `agents` namespace and three concurrent threads including the root. Show spawn metadata, model overrides and `wait_agent`. Show the standard `spawn_agent`, `followup_task` and `wait_agent` signatures in compact native `exec` unless the catalog overrides them. Keep the effective signatures in `ALL_TOOLS`. When `wait_agent` is enabled, give every agent that can delegate the same [wait policy](../codex-rs/prompts/src/multi_agent_instructions.rs): do non-overlapping work first, wait in minutes, and hand long waits to a lower-cost worker when context is large. Keep it free of model names. Default `wait_agent` timeouts to a 30-second minimum, 5-minute default and 1-hour maximum; fit unset limits to configured ones. Hide direct messages and service-tier overrides. Keep `followup_task` and passive Board posts.
- Preserve recorded versions, canonical bytes and metadata-less V1 resumes. Only explicit `features.multi_agent_v2 = true` upgrades V1. A new thread started disabled stays disabled. A temporary opt-out on resume must not overwrite the saved version in turn records or compaction checkpoints.
- `agents.enabled = false`, `--no-subagents` and `features.multi_agent_v2 = false` disable subagent tools and the automatic Board. `features.agent_message_board = false` disables only the native Board. Keep explicit host connections separate.
- During sync distinguish execution producers from readers. Check `multi_agent_v1`, `create_spawn_agent_tool_v1`, `SpawnConfigVersion`, `spawn_agent_with_source`, `close_agent` and `resume_agent`. Preserve mailbox, residency, tree shutdown, native runtimes and [suspended descendant loading](../codex-rs/core/src/agent/control/suspended.rs).

### Multi-agent V2 depth

Only roots spawn agents. Use more root threads for a larger swarm. Cap `[agents] max_depth` at 1 when loading config, so shared configs still load. Root is 0. Keep the shared tree code and saved nested sessions. At or above the limit, omit spawn and model lookup tools, concurrency guidance and the spawn model catalog. Keep role and communication instructions, existing agents and their controls. Full forks keep the parent's guidance and catalog in requests: never filter an inherited prefix, append the child's restrictions after it. Reject deeper creation before child preparation, including requests outside the model tool path. Do not describe nesting in prompts or tool text: the missing tool and the refused call enforce it.

### Agent identity and instructions

Require an explicit, nonblank `agent_type` on every `spawn_agent` call, even when only `default` is available. Use `default` for investigation and implementation; the assignment determines edit authority. Keep custom roles and no built-in `worker`. In developer context, [identify](../codex-rs/core/src/context/world_state/model.rs) ordinary agents as `root` or `subagent` with their effective SEN model ID, not their configured role name, an ancestor’s identity or a provider’s private routing. Exclude internal workers.

Append the identity on first use and when it changes. Restore it for a fresh context window or a resumed thread without identity state. Do not rewrite earlier messages or repeat unchanged identity on every step. Switching models can still miss the provider's cache.

Do not emit `<multi_agent_mode>`, even when catalog or config text is set. Omit legacy blocks from SEN-managed model requests without rewriting saved rollouts or native transcripts. Keep role and concurrency guidance, agent tools, and the shared config, catalog, and wire formats.

At startup and cold reload, use `$CODEX_HOME/SUBAGENTS.md` instead of global `AGENTS.md` and `AGENTS.override.md` for fresh and full-history children. Empty clears global instructions. Missing keeps inheritance. Other read errors stop startup. Keep project and host instructions, root, and internal workers unchanged. Append normal updates to full history without rewriting it.

### Role configuration restrictions

- In role TOML or `[agents.<role>]`, `fork_turns = "none"` forces a fresh child even for an otherwise valid full fork. Keep explicit retained items and the task message. Supply the role description directly or in the file. Start a new parent chat after changing fork policy.
- Set `include_parent_user_messages = true` in a role file or `[agents.<role>]` to append a snapshot of the root’s own user text to fresh tasks and follow-ups. Off by default. Keep complete user text from the active history in conversation order, preferring recent messages within 32 KiB. Warn the recipient about missing or incomplete history without blocking delivery. Full forks already include the parent transcript.
- Role files can disable search (`web_search = "disabled"`) or System1 (`[system1] enabled = false`); they cannot enable either against parent restrictions. Otherwise inherit the parent’s live mode. Preserve restrictions across reload.
- Top-level role `collaboration = false` disables messaging, board and spawn tools for those children via `subagent_tools.collaboration`, not final result delivery. True or absent inherits.
- Role `[system1]` bounds and rubric apply to the child across model changes and reload. Validate the merged ordinary range and nonblank rubric (4,096 UTF-8 bytes maximum). Respect higher-precedence inherited configuration. Restore non-role values before applying a nested child’s own role. See [effort selection](#effort-selection).

### Subagent context windows, reasoning defaults, service tiers, and picker

- Resolve explicit spawn `model`, then role model, then inheritance before effort and runtime selection. Keep `agent_type`, constraints and role effort. Reject incompatible settings without switching runtimes. Spawned subagents may select or inherit [Antigravity](model-providers.md#external-runtime-boundary) only with fresh history and a local environment. Without Full Access, warn and continue. Keep root-only capabilities restricted.
- V2 `spawn_agent` requires `fork_turns="none"` or `"all"`. Legacy positive integer strings request all. Only SEN-managed models on the same provider route support full history. Reject unsupported full forks before launch rather than silently downgrading or copying portable context. Mark incompatible destinations in the catalog and recheck admission at spawn. For an eligible fresh child, use `"none"` and supply a self-contained assignment.
- Top-level `max_child_fork_percent` (1–100, omitted by default) caps inherited history after compaction and rollback against the destination’s usable window after overrides and headroom. Reject unknown windows or oversized forks. Compact first or hand off a fresh task. Apply in a new parent chat. This does not cap billing.
- Top-level `require_spawn_agent_model` defaults to true. Set it to false to allow inheritance. The default requires an explicit model only for the V2 tool with `expose_spawn_agent_model_overrides`, not RPCs or internal spawns. Do not nest the key under `[features.multi_agent_v2]`: stock rejects unknown keys there.

| Child setting | Resolution |
| --- | --- |
| `[subagent_default_reasoning]` | Explicit spawn effort, role, exact canonical ID mapping, then ordinary agent default/inheritance. Apply once at spawn before validation and tier selection. Persist effort; do not reapply defaults on reload/model change. |
| `subagent_model_context_windows` | Use [one policy](../codex-rs/core/src/session/step_settings.rs) for the advertised catalog, startup, model changes and reload across providers. Resolve positive role `model_context_window`, exact V2 model ID mapping, then inherited scalar. Otherwise select 272,000 tokens before headroom if the catalog capacity supports it; retain the normal window for smaller models. With `features.subagent_default_context_limits`, skip scalar inheritance and use model defaults instead of 272,000. Clamp to catalog maxima. Never leak a parent match into a grandchild. |
| `[subagent_service_tiers]` | Explicit child tier, then final model and effort mapping, then inheritance. Mappings override later root tier changes. Explicit `default` stops inheritance. Reject unsupported tiers and disabled Fast. |

Apply these to spawned children, not roots or internal workers. Under `[features.multi_agent_v2]`, `expose_spawn_agent_service_tier = true` exposes optional `spawn_agent.service_tier` when model selection is exposed. It defaults off. Explicit choices survive reload.

`/subagents` labels:

- Show known model and effort using [compact status rules](#compact-status-line). Add `-fast` for matched or inherited Fast only. Matched `default` stops inheritance. Do not guess settings or change thread-ID descriptions or navigation.
- Show known positive configured capacity: `sol61-hig-fast-272k` or `sol61-max-272k`. Use exact map matches only for canonical-path V2 children. Otherwise use the scalar, including for main and V1. Omit unknown or nonpositive values. Never infer catalog values.
- Show settings before clamping and headroom, not confirmed routing, capacity, usage, or remaining context. Keep other metadata and navigation. Apply in TUI only. Add no APIs or request tracking.

### Model catalog instruction visibility

Top-level `include_model_catalog_in_spawn_agent_list` defaults true. False suppresses generated spawn lists and `<model_catalog>` without changing custom descriptions, validation, arguments or history. Keep `model_catalog_in_context` placement independent. Opt-in `features.model_catalog_lookup` can still expose [list_agent_models](../codex-rs/core/src/tools/handlers/list_agent_models.rs) and catalog-change notices when spawning and model overrides are available.

Optional top-level `subagent_model_list` selects model IDs in user order for inline lists and lookup. Omit it for automatic picker-visible selection. `[]` advertises none. Explicit IDs can select hidden loaded models. Deduplicate and advertise the first five. Keep the 1,000-byte context limit. Before truncation, validate every ID against the loaded catalog and spawning backend. Reject invalid IDs without fallback. Do not restrict spawning or change the picker.

Inline catalogs show usable child context after exact model settings, provider clamping, and headroom, before role overrides. Do not start discovery for missing sizes. Show a configured Claude auto-compaction window as a setting, not capacity. Do not guess native-managed or unknown capacity.

### Plaintext inter-agent messages

Keep `spawn_agent`, `send_message` and `followup_task` messages plaintext in the V2 runtime, including Code Mode and namespaced calls. Strip top-level `encrypted` property markers from bundled and override schemas; preserve nested markers. Allow schemas without `message`. Deliver `AgentMessage::Plaintext` regardless of `encrypted_function_args`. On sync inspect `with_encrypted`, schema markers and `AgentMessage::Encrypted` producers.

Preserve encryption for reasoning, compaction, replay and old ciphertext. Raw items, transcripts and tool-result logs can expose plaintext outside `collaboration`. Keep typed `interAgentMessage` display separate from generic tool rendering and model context.

In V2 and V3, `disable_direct_message` hides `send_message`, including in Code Mode. Keep `followup_task` available when agent tools are enabled. It delivers the assignment text without board access. Keep board `post` notifications passive. Preserve V3 stop, automatic child completion results, and durable explicit parent-message delivery where configured.

- In parent-owned child transcripts, display full plaintext assignments and messages in both directions, live and replayed. Never display ciphertext. Preserve main summaries. Use the known role in the header and dim `key: value` rows for supplied non-message arguments. Persist display metadata locally; do not infer missing values or parse assignment text.
- After initialization, `asmTranscript/enable` version 1 opts this connection into display. TUI opts in before reading and after reconnect. Otherwise omit `interAgentMessage` from snapshots, pages and notifications. Preserve normal history, summaries and storage cursors. Skip filtered pages until a visible row or EOF. Never render communications as user messages.
- Show messages delivered from other chats as `functionCallOutput` items on every runtime. Native runtimes convert them to labeled context only for the prompt and model history. The label must identify the other chat as the source and tell the model to act on the message as the user’s request. Do not extend that authority to ordinary tool results. For HTTP providers other than OpenAI, send chat and plaintext agent messages as user messages in the request copy only. Together rejects the OpenAI item types, and one rejected item blocks every later turn.
- Check live and Desktop display separately from interoperability. A stock-reader pass is not rendering evidence.

### Derived history storage

- Preserve [history migrations](../codex-rs/state/thread_history_migrations/) in SEN’s `asm_thread_history_3.sqlite`, separate from stock `thread_history_1.sqlite` and prior ASM caches. Migrations 0010–0013 cover communication projection, spawn arguments, caller turn IDs and item revision checkpoints. Version 3 adds note receipt rows. Older SEN binaries keep version 2, because they do not write these rows or hide them from ordinary clients. Rebuild derived data only. Keep [turn metadata](../codex-rs/app-server/src/turn_metadata.rs) in `asm_turn_metadata_4.sqlite`, not the history store or Memento.
- Catch up only visited segments and newer turn-shadowing dependencies. Serialize per segment, retry failures and cancellation, and require matching source revision and SQLite checkpoint before reuse. A committed batch alone is insufficient. Avoid decoding unchanged compressed data. Do not invent outgoing display records or missing incoming turn metadata. Follow the [compatibility gate](#shared-compatibility-gate) for recovery.

## TUI and Desktop

### Context audit

Use one read-only `/context-audit` for the selected thread: current instructions and historical instruction records, Memento activity and current files, local Board discussions, and context windows with model and provider changes. Show unavailable records explicitly. A matching read is evidence of access, not understanding. Keep current data distinct from historical evidence and provider internals. Do not fetch remote data, run inference, or append inspection results to history.

- Gate `thread/contextAudit` on `asmTranscript/enable` v1. Advertise `contextAudit` in that reply. Without support, show unknown counts even on a fresh thread. Read only the loaded thread and its bound stores. Use original owned rollout records, not copied fork prefixes. A portable handoff starts a separate audit; inspect the original on its source thread.
- Separate loaded configuration and source paths from historical AGENTS.md snapshots and changes and attributed developer/system messages. Neither proves submission or provider receipt.
- Only a successful local note operation produces a receipt in the history-only metadata of its result. Bind receipts to the calling thread, including permitted operations on another agent’s notes. The live indicator and audit use the same receipt. A saved call and JSON result alone are unverified, including in older sessions. Report unmatched reads per file; reading one note does not establish access to another.
- Persist transition kind, initiator and thread-scoped cumulative counts with the existing compaction checkpoint. Flush the reset completion in the same batch before publishing it live. Never count attempts, generic completion notifications, audio evictions or native SDK state saves as summaries. Do not infer hidden transitions from changes in token usage.
- Show successful local note writes, appends and nonempty reads, installed Memento resets and manual, automatic or agent summaries live. A reset is not evidence of a save. In the TUI, use the existing native activity display format. In Desktop, show note operations and resets as display-only async messages, because Desktop folds tool rows into collapsed activity. Never add these messages to saved history or model context, and never send an actual MCP request. Keep Desktop's native row for summaries. Show the operation, its extent and the note title, such as “✓ Note appended (2 lines, 310 B) · plan.md” or “✓ Note read (line 2 of 3) · plan.md”, but never the note text. Take read ranges from the saved result. Keep write mode, write size and read offset in the host-only receipt, not in the model-visible result. Older write receipts show “✓ Notes updated”.
- In the TUI and stock Desktop, show a confirmed Memento reset once as “New context started · Memento”, both live and on reopen. Do not start a compaction timer or show a generic compaction row for that reset. Keep native compaction behavior for real summaries. On reopen, rebuild note rows from the saved receipts of confirmed operations, with the same projection as the live rows. Do not store a separate display record. Hide note rows from ordinary clients and from thread tool output that a model reads.
- Preserve the native boundary in storage and for ordinary clients. Reserve a reset-specific opaque item ID so UI projections can identify the boundary without scanning history. In legacy event-only replay, use the matching typed checkpoint in the same turn. Leave unmarked boundaries generic rather than guessing. Desktop receives only standard item types; its identity does not grant audit access. Verify rendering in the target client, not just delivery.
- Include `Ctx32%·N4/3·R2·S0` automatically on the built-in TUI status line: context usage, note writes/reads, resets and summaries. Count each confirmed write or append on the left and each nonempty `memo.read_file` result on the right, regardless of filename. Exclude searches, listings and failed calls. Older filename-specific totals cannot establish the note count. Count only SEN-confirmed activity, including native bridge operations, never provider-internal changes. Show `?` for unknown totals. Respect hidden and provider-rendered footers. Restore counts during normal context reconstruction, then update them incrementally. Never start a history scan for the footer. If a stock boundary omits totals, the existing resume reader may look back up to 8 MiB in that segment for the last confirmed counts. Mark these with `*` and exclude unclassified transitions. Without a verified baseline, show unknown. Invalidate cached totals and pending requests on revert. Reserve original-history scans for explicit inspection; never use a display cursor for model recovery.

### CLI resume matching

`sen resume <text>` searches eligible active sessions across working directories under existing provider rules. Match trimmed, lowercase-normalized substrings of displayed names or unnamed-session previews, or match UUID prefixes. Resume a unique match or filter the existing picker to matching IDs. Keep direct full-UUID lookup. Do not prefer exact names. Keep exact matching and duplicate rejection for fork, archive/delete, and queue commands. Count matching previews for ambiguity. Require a UUID for every forced deletion; names always require confirmation.

### TUI automatic session names

Use upstream one-time naming from the first user message, manual `/rename` suggestions, and `set_thread_title`. Keep personal naming and refresh guidance in global `AGENTS.md`, not a TUI scheduler. Preserve native-runtime exclusions and Desktop behavior.

### Account-security setup reminder

The TUI suppresses optional Daybreak setup reminders even on refresh or reconnect. Keep the explicit account-security RPC, authentication, security enforcement, approvals, email and usage banners.

### Saved forks and upstream sides

- For an idle saved local root with readable Memento, use a fresh window in the same thread when changing HTTP providers or moving between native and HTTP runtimes, between native runtimes, or between Claude or Cursor models. Preserve same-route model changes that already work in place. Confirm in the picker. Use standalone `thread/settings/update` with the catalog model and optional effort and service tier. Never switch runtimes through steering, turn overrides or resume. Require existing permissions. An unconfirmed native turn does not block the switch.
- Keep the session, agent tree, Board, notes, recall and cumulative spending. Close the old native process before committing the window. Start with destination instructions, not a summary, transcript replay or old provider conversation. No implicit model call writes a checkpoint: save important work before switching, or recover it with recall. Use a separate portable fork when explicitly requested or when the picker cannot offer an in-place switch.
- Build the initial prefix, `new_context` and provider windows with the same layout. Put changing window IDs and note hints after reusable instructions. Preserve client context ordering when a submission includes extra context. Handoff starts without the old provider’s client map; resubmit any values needed at the destination. Preserve session cache routing, not a guarantee of cache hits.
- Resolve explicitly selected models as for child agents: use native execution, the catalog binding, or the configured base HTTP provider when leaving a bound catalog. Publish the destination client and catalog together. Do not reuse the previous provider’s transport or credentials. Persist the selected route with the empty window; cold resume keeps that route after a binding edit, including before the first destination turn. Drop the old provider’s rate limits; show none if the destination reports none.

- Ordinary same-provider root forks retain the effective parent prompt-cache routing key; shared routing does not guarantee a cache hit. Portable handoffs use new keys and destination instructions and permissions. Never execute inherited tools.
- For portable manual forks and model handoffs, use retained, attributable user and assistant messages after compaction and rollback. Preserve role, order and supported inline images. Reject unsupported authored attachments. Exclude private runtime state, encryption, reasoning, tool calls/results and source instructions.
- `[handoff].max_history_bytes` defaults to 64,000 serialized bytes. Try latest user, latest assistant, earliest user, then newest remaining messages. Skip whole messages that do not fit. Send chronologically or start empty. Leave originals intact. This is not a native fork, subagent or new-request budget. No per-transfer prompts or provider lists.

#### Side chats

- `/side` and `/btw` inherit parent model, effort and service tier via ordinary settings. `/model` changes only that chat. Saved and temporary Sides can also switch provider or runtime in place while idle, in the TUI and Desktop, even when Main cannot. Preserve Reserve and per-turn restrictions.
- Apply normal approvals and permissions. The user boundary makes inherited work reference-only until a new request. Put subagent prohibition and storage restrictions in developer instructions, not new execution gates. Prepend nonblank `side_prompt` unchanged to Side policy only. Inject once at inherited boundaries and retain through compaction.
- A Side switch gives the destination its instructions plus a bounded text copy, not Memento recovery. Project the Side's own messages first, then fill the remaining `[handoff].max_history_bytes` with parent messages (at most 4 KiB for native destinations). Keep the boundary between them, and pin it through compaction (up to 4 KiB, because Desktop can append a parent reference) so parent requests cannot become active. Omit tool calls, results, reasoning and compaction summaries. Replace media that is too large or unsupported by the destination with a note, never dropping the message around it. Hide message-board tools while the Side runs on Claude, as in a Side opened there. Restore them, and keep the parent's subagent restrictions, on return to HTTP. If the Side was opened or reopened on Claude, the board tools return only after it is reopened on HTTP. Same-model Sides never take this path and must send the same inherited request prefix and cache key as before.
- A bound provider's model list omits other providers. The TUI adds the default catalog to its picker for Main and Side, loading the server's unfiltered list when the default provider is itself bound. Stock Desktop has only one list, so `model/list` appends the default catalog for the "Codex Desktop" client only.
- Non-native chats use upstream storage selection. Temporary chats stay pathless, unlisted and in memory; no worktree attachment. Preserve saved attachments, navigation, reopening, archive, rename and tab controls. Snapshot history, not execution: complete pending Main calls only in the fork’s interrupted suffix. Never modify, cancel or rerun Main or ancestor work.
- Native Claude, Cursor and Antigravity start fresh. Prefer saved TUI attachments where supported, otherwise use a temporary Side. Honor explicit temporary requests. Keep Antigravity’s warning about tools outside SEN policies. Seed at most one completed parent exchange (user text and final answer, 4 KiB total), not runtime state, tool output or portable history. Replace oversized seeds with a notice. Supply the parent ID for explicit chat reads one completed turn at a time; do not auto-refresh or read rollout files.
- [Desktop translation](../codex-rs/app-server/src/request_processors/desktop_side.rs) requires the complete known developer block (Desktop 26.1027.51404). Unknown wording retains ordinary behavior. Checkpoint policy and prompt before returning a fork. Translate the complete opening user boundary, alone or before a paragraph break, and mark reference paragraphs inactive. Native forks substitute their own seed; native starts may keep bounded client reference text.
- [TUI discovery](../codex-rs/tui/src/app_server_session/side_chat_history.rs) can recognize a saved child by the opening boundary before its first turn, even without a source tag. Discovery grants no deletion rights over Desktop attachments. Preserve confirmed parent paths without resolving symlinks, strict fork checks and unchanged client APIs.
- Keep `/parallel` retired. Old chats remain ordinary threads with unchanged IDs, canonical history, boundaries and permissions. Do not trim history, restore pairings or migrate personal metadata.

Stack-budget exception to async instrumentation: leave `start_companion_conversation` and `select_agent_thread_and_discard_side` uninstrumented. Tracing wrappers exhaust the unchanged 16 MiB UI stack by duplicating large futures in unoptimized poll frames. Keep companion event-dispatch futures boxed. Do not increase stack limits. Construct startup and run-loop event futures through a separate non-inlined closure at existing allocation sites. This keeps construction temporaries out of the run-loop poll frame. Do not substitute a nested selection allocation.

### Conversation switching

In `sen resume`, Esc clears a nonempty search or exits the picker if the search is empty. Do not start a new session. Keep the startup `sen fork` fallback unchanged.

When a [thread read](../codex-rs/tui/src/app/session_lifecycle.rs) omits settings, retain that thread’s cached permissions. On reconnect use the server-confirmed settings for the destination, never another thread’s overrides.

During owned fullscreen switches, hold the displayed frame and terminal diff buffer until destination replay completes. Draw the destination once. Continue background collection and ordered current-history replay. The parked screen is not authoritative. Preserve native-scrollback clearing. No experimental workspace feature is required.

### Recap session ID

End manual and automatic TUI recaps with dimmed `Session: <id>` after any next action. Use the displayed conversation ID, not the generation thread. Preserve generation and timing.

### Turn completion footer

Use one dimmed logical line with 24-hour local time: `Worked 5s • 11:05 • 12.4k in • 9.8k cc • 820|600 ou • 3ag • <session-id>`.

- Preserve timing, optional runtime metrics, and narrow wrapping. Use displayed conversation ID, not turn ID.
- Show provider-reported turn totals, including compaction. Include cached input in input and reasoning in output. Omit unknown counts; never substitute context estimates or session totals. Reuse saved usage. Paginated history may omit counts without migration.
- `Nag` counts distinct related subagents observed running during a live turn, including descendants and already-running agents. Keep counts across view switches. Omit restored counts without an observed start. Keep tokens parent-only and requests/accounting unchanged.

### Copy and compose

In fullscreen `/copy`, start on the latest completed reply. Use Up/Down to move between turns and Left/Right to select a prompt, code block, or quote within a turn. Enter copies the selection. Preserve `Ctrl+O` and inline copy behavior. `/copyid` copies only the displayed session ID using the existing clipboard. Do not open `/status`, reply, or show a picker. Allow during tasks, sides, and parent-owned child views. Report missing IDs and clipboard failures. Preserve `/copy` and platform support.

### Multiline-aware Enter

Opt-in `[tui] multiline_enter = true` makes plain Enter send single-line drafts or add newlines to multiline drafts, including collapsed pending pastes. Keep defaults. Require plain Enter in both submit and editor-newline bindings. Keep custom keymaps and popup actions. Modified submit sends and flushes pending pastes.

Example: `[tui.keymap.composer] submit = ["enter", "ctrl-enter"]`; `[tui.keymap.editor] insert_newline = ["enter", "shift-enter"]`. Use Shift+Enter to start multiline input. Use Ctrl+Enter to send. The terminal must support the modifiers. Keep queue bindings. Vim Insert and Replace use editor-newline bindings. Normal keeps editing behavior.

### Composer destination

Show Main or Side in the composer’s top-right padding. Use a bold filled badge with a space on each side. Use neutral for Main and magenta for companions. Use contrasting text. Add no borders. Do not recolor markers or input. Use active thread state, not footer text. Keep input geometry.

### Click-to-quote

Opt in with `[tui] click_to_quote = true` in owned fullscreen only. Preserve native scrollback.

- Copy selections normally. A composer click attaches the actual selection, not clipboard text, without a model request. Clear pending selection on explicit deselection, navigation or thread change, not clipboard-confirmed deselection or timeout.
- Keep references with drafts. Whole-draft replacement supplies its own quotes; history navigation must not overwrite a quote-only draft. Show numbered removable previews above the composer. Scroll attachments separately when height is limited. Keep global indices while scrolling.
- Show a numbered optional comment per attachment. Submit literal numbered blockquotes and entered comments, not placeholders. Keep ordinary text unnumbered. Do not activate skills or apps from quotes. Resolve comments and explicit structured mentions normally.
- Track generated prefixes separately from user lists. Escape comment numbers in Markdown. Empty generated rows are not sent. Plain Enter on an empty generated comment clears the number and leaves a blank line instead of sending. Preserve modified submit behavior.
- Only × removes a reference. Renumber remaining references and comments; retain any removed comment as ordinary text. Preserve associations across switches and detach uncertain ones after external edits. Sending or queueing preserves reading position or live follow.
- Reject references alone or the complete quoted submission over 10,000 UTF-8 bytes including numbering, quoting and expanded pastes. Preserve the draft. Never truncate or impose a count limit. Unquoted limits are separate. No hidden instructions, wire extensions or history rewrites.

### Compact Markdown links

- Render named web links and resolvable local file links as OSC 8 labels without destination suffixes. Keep bare URLs visible. Do not require terminal detection.
- Resolve relative paths lexically against session cwd. Do not read the filesystem or frontend home. Preserve encoding/location fragments. Line opening depends on terminal/editor.
- Show unsupported/unresolved destinations. Keep destinations in text-only output. Reuse hyperlink layout/output transport. Keep trusted artifact capabilities separate.

### Transcript spacing

Keep Markdown paragraphs, code blocks, and list items adjacent during streaming and completion. Keep code-block blanks, raw output, message boundaries, and user padding.

### Collapsed tool calls

`[tui] collapse_tool_calls = true` opts in. The default is `false`. In rich fullscreen:

- Group consecutive shell, MCP, and dynamic calls, routine V2 interactions and waits, and normal agent starts and completions into one expandable summary.
- Count calls, starts, and completions separately. Do not count lifecycle notices as calls or running tools. List distinct command or tool names and agent paths in first-use order.
- Count each successful child message or follow-up once. Count matching wait start and end previews once per contiguous group. Clear the running state of completed waits. Keep result, failed, and interrupted waits visible.
- Use `+N more` for overflow. `[tui] collapse_tool_calls_max_lines` takes a positive integer and defaults to `1`. It limits counts and names in new headers. Wrap larger budgets. Keep reading snapshots on resize and allow further wrapping. Ellipsize counts that cannot fit.
- Split groups on interruption, other activity, or chat messages. Keep active tools in separate short rows until committed history contains them.
- Collapse runs of two or more standalone agent commands with reported nonzero exits into a separate summary, e.g. `▸ 3 exited (2:rg; 101:abc; 1:aslfd)`. List each status and command name in order. Keep lone exits, other failures, and approvals visible.
- On expansion, restore previews and order. Preserve execution and model history, raw output, and the full transcript. When off, keep existing rendering.

### Completed turn activity

- In rich owned transcripts, show commentary and tools live. When the final answer starts, fold that turn's commentary, reasoning, and successful tool previews under expandable `Worked …`. On successful completion, fold unphased legacy output except the last answer.
- Keep user messages, notices, failures, approvals, and final answers visible. Leave interrupted turns without answers unfolded. Keep original cells for raw and full transcripts, copy sources, execution history, and model history. Preserve native scrollback.
- Reuse disclosure controls. Index new cells once. Rebuild only for structural history changes. Cache at most 64 rendered fold layouts. Do not format hidden output.

### Compact status line

- Join parts with `·` and no spaces. Use `CtxN%` or `CtxN%left` for used or remaining context. Keep `fast-mode`: `⚡S` Standard, `⚡F` Fast, `⚡U` Ultrafast, `⚡X` Flex. For other tiers, prefix the catalog name or ID with `⚡`. Show compact capacity without `window`, also in `/statusline` previews.
- Lowercase model labels. Remove `gpt-`. Keep at most three letters, also for aliases. Append all version digits without separators: `GPT-6-Astra` → `ast6`, `GPT-6.1-Sol` → `sol61`, `Terra 5.6` → `ter56`. Omit the suffix if no digits exist.
- Use three letters for effort, also in model-with-reasoning: `medium` → `med`, `high` → `hig`, `xhigh` → `xhi`.
- Apply to the footer, `/statusline` previews, and `/subagents` model info. Keep IDs, other picker labels, titles, paths, roles, colors, order, and single-row truncation. Remove the space before the role only in the footer: `Main[default]`.
- Opt-in `active-agents` in `/statusline` or `tui.status_line` shows running subagent threads and side chats for the primary conversation, e.g. `↳2:5·◫1`. Count running versus all known subagents, including descendants and finished threads in the total. Hide each idle category and omit the item from the inactive pane’s frozen footer. Reuse observed thread activity without polling, timers, or per-frame scans. Keep the completion footer’s distinct per-turn total separate.
- Opt-in `cache-hit-rate` in `/statusline` or `tui.status_line` does not change defaults. Show the latest reported cached-to-input ratio for this thread as `CchN.N%`, to one decimal. Reuse usage. Do not add averages, totals, requests, or APIs. Hide unknown or zero-input usage. Missing cache detail looks like reported zero.
- Opt-in `output-tps` does not change defaults. Show rounded `Ntps` for the latest successful ordinary Responses request or native Claude message. Divide reported `output_tokens - reasoning_output_tokens` by time from the first nonempty text or tool-argument delta to completion. Exclude reasoning deltas from the timing start. Require explicit reasoning-token usage.
- Exclude failures, retry waits, compaction, warmup, tools, other threads, and initial latency. This measures streaming, not pure decoding. Buffering can change it. For Claude, use matching root `message_delta` output and thinking usage and `message_stop`, not turn totals or native children. Cursor TPS is unavailable. Omit requests with no generated deltas or zero-millisecond duration.
- At live completion, calculate TPS once. Use the existing usage event and refresh. Cache TUI text. Add no notifications, redraw requests, timers, or estimates. Retain the last valid value across failures. If timing or usage is absent, omit it. Do not infer it from replay.

### Flat reasoning-effort picker

Show all supported efforts, including Max/Ultra, in one list without “More reasoning…”. Keep persistence, Plan-mode scope, and explicit-picker requirements for shortcuts that raise effort to Ultra.

### Desktop agent-created worktrees

After approval, app-server delivers `codex_app.send_message_to_thread` itself when the target is loaded on this host, or is saved here and the call omits `hostId`. For an explicit remote `hostId` and an unloaded target, try Desktop first and deliver locally only if the request definitely was not sent. Send `hostId: "local"` and unknown targets only to Desktop. Never deliver twice. Do not cap message length. When Desktop reconnects, update only the `codex_app` endpoint and headers of loaded chats.

Always list `send_message_to_thread`, `create_thread` and `fork_thread` in Desktop chats, with or without a Desktop connection. App-server creates chats in directories and projects it can resolve on this host and forks chats saved here. Desktop keeps worktrees, other hosts and unresolved projects. Once a local create or fork may have started, never forward it, and return the chat ID with any error. Do not change provider attribution to decide which chats get these tools.

Apply the same rule to `list_threads`, `read_thread`, `wait_threads`, `set_thread_title` and `set_thread_archived`. List through Desktop when it is connected; otherwise list this host and report other hosts and sources as unavailable. Limit reads and waits to the caller's account. Never replay a rename or archive that Desktop may have received. If a call needs Desktop and no client is connected, return an error instead of waiting.

On the thread host, app-server handles recognized `codex_app.create_worktree` and `attach_worktree` dynamic tools. Create or attach durable managed worktrees. Do not change chat cwd, workspace roots, or skills. Return paths for explicit execution. Do not call the Desktop handler that changes workspace. Keep explicit navigation.

Reject explicitly untrusted chat or source projects. Allow unset trust, like TUI. Require non-ephemeral chats, local execution, and durable attachments. Allow immediate completion with `allowAsync: true`. Recover partial registration without duplicate checkouts. Verify attachment rendering and next-turn skill retention in Desktop. Backend checks are not enough.
