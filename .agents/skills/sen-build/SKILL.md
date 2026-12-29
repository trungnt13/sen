---
name: sen-build
description: Use before local SEN Cargo or just builds, checks, Clippy, nextest, cache work and binary handoffs.
---

# Build

Check disk space before Cargo. For large builds on `tn`, put target and intermediate files on task-owned ext4 storage. Override defaults to avoid root and other worktrees' volumes. For syncs and releases, record free space and safe removals. Ask if space is insufficient.

## Cargo ownership and caches

- Use the [wrapper](../../../scripts/local-cargo.py), usually through `just`. The lease owner runs builds, checks, Clippy and nextest. Send required checks to the owner. Review code or prepare live checks during builds.
- On Unix, the wrapper checks `CODEX_THREAD_ID` against the lease. For an explicit `--owner`, set `SEN_VALIDATION_OWNER` instead. Never borrow an ID. Direct Cargo, unidentified shells, CI and Windows bypass this check.
- Use `dev-small` for local recipes, generators, package assembly, source runners and VS Code Rust checks. For direct Cargo builds, runs, checks and Clippy, specify `--profile dev-small`. For nextest, use `--cargo-profile`, not `--profile`. Keep explicit overrides. Do not change CI, benchmarks, Dylint, Windows setup, sandbox smoke utilities or VS Code run and test profiles.
- Use separate caches in main's `codex-rs/target/checkouts/`. Keep the absolute [Rust wrapper](../../../scripts/local-rustc-workspace.sh) path. If an override removes isolation, use a private target.
- Serialize builds per target only. Preserve interactive I/O. Release the build lock before program execution. Wait for Cargo before switching or releasing a checkout. Never stop Rust commands by PID.
- On Unix, use `just build-status` instead of polling. Check queue, cleanup, Cargo and total seconds for that target.
- Keep paths and `CARGO_LOG` stable. Check inputs and fingerprint reasons in main's `.agents/dev-build-cache/<date>/` before diagnosing rebuilds.
- On Linux, managed builds remove other caches after two idle days. Below 200 GiB free, remove caches after one idle hour, oldest first. Remove local incremental state after two days. Exclude explicit targets, locked caches and caches with running executables. Log removals.

## Inputs and handoff

- Find the checkout cache with `python3 scripts/local-cargo.py --print-target-dir`. Preserve explicit `CARGO_TARGET_DIR` and Cargo target-directory options.
- Keep native host mode, toolchain, profile, features, flags, checkout, and cache stable. Do not add `--target` merely to name the host. Timestamp, source, version, and other input changes can force rebuilds.
- Reuse matching verified [fork V8](../sen-release/references/contract.md#v8-dependency-release). Export the same verified absolute `RUSTY_V8_ARCHIVE` and `RUSTY_V8_SRC_BINDING_PATH`. Old Cargo fingerprints do not prove validity.
- Export `AWS_LC_SYS_NO_JITTER_ENTROPY=1` consistently; changes rebuild AWS-LC and dependents.
- Run `just build-dev` for a live check or handoff. Fix compile errors and repeat the build.
- Build `codex` and `codex-code-mode-host` from one checkout with the same native target and `dev-small` profile. Verify the producing checkout. Test executables are not this pair.
- Before releasing shared-cache ownership, verify real copies of both executable siblings in one task-owned directory under the checkout, e.g. `.agents/test-bin/<build-id>/`. Do not use symlinks or hard links. Record source commit, build inputs, absolute paths, and SHA-256 hashes. Test and hand off this unchanged pair with its evidence, not overwriteable shared-target executables.

For ordinary runtime/UI checks, use the verified absolute copied CLI with `--no-daemon` and [real-session isolation](../sen-live-check/SKILL.md). This uses the embedded backend and sibling helper without changing/stopping the shared daemon. Check daemon/remote behavior separately when needed; `codex agents` and `--remote` cannot use `--no-daemon`.

Before handoff, verify both files, CLI `--version`, both `--help` commands, and pair source identity. Help does not prove model/tool operation. When safe, hand off before automated checks finish. Report verified absolute paths, build time, a manual check, and pending checks. After runtime edits, rebuild and copy both; never present old binaries as current. Get permission before replacing installed binaries.

## Focused tests

For related, requested tests with known nextest binary IDs, batch them in one checkout: `just test --batch codex-state codex-cli::login -- --exact NAME1 NAME2`. Use `package` for library tests, `package::target` for integration tests and `package::bin/name` for binary unit tests. Keep the same IDs across retries and vary only the test names after `--` to reuse compiled features. Names apply across the selected binaries. Keep separate runs when individual package features matter, or use ordinary `just test` when targets are unknown.
