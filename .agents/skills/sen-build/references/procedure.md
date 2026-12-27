# Build procedure

Read the [fork guide](../../../../docs/porting-from-codex.md#build-the-binary-first) for governing requirements.

- Local `just` recipes default to this checkout's cache in main's `codex-rs/target/checkouts/`. Find it with `python3 scripts/local-cargo.py --print-target-dir`. Preserve explicit `CARGO_TARGET_DIR` and Cargo target-directory options.
- Keep native host mode, toolchain, profile, features, flags, checkout, and cache stable. Do not add `--target` merely to name the host. Timestamp, source, version, and other input changes can force rebuilds.
- Reuse matching verified [fork V8](../../sen-release/references/contract.md#v8-dependency-release). Export the same verified absolute `RUSTY_V8_ARCHIVE` and `RUSTY_V8_SRC_BINDING_PATH`. Old Cargo fingerprints do not prove validity.
- Export `AWS_LC_SYS_NO_JITTER_ENTROPY=1` consistently; changes rebuild AWS-LC and dependents.
- [Choose the next validation step](../../../../docs/porting-from-codex.md#choose-the-next-validation-step). The lease owner runs `just build-dev` directly for the binary pair, without a preliminary check for the same scope. Keep all distinct checks. Other agents send required coverage to the owner.
- Prioritize `codex` and `codex-code-mode-host` with matching source, native target, and `dev-small` profile. Serialize Cargo jobs sharing a target directory. Verify the producing checkout; test executables are not this pair. During builds, inspect independent code and affected tests/snapshots.
- Before releasing shared-cache ownership, verify real copies of both executable siblings in one task-owned directory under the checkout, e.g. `.agents/test-bin/<build-id>/`. Do not use symlinks or hard links. Record source commit, build inputs, absolute paths, and SHA-256 hashes. Test and hand off this unchanged pair with its evidence, not overwriteable shared-target executables.

For ordinary runtime/UI checks, use the verified absolute copied CLI with `--no-daemon` and [real-session isolation](../../sen-live-check/SKILL.md). This uses the embedded backend and sibling helper without changing/stopping the shared daemon. Check daemon/remote behavior separately when needed; `codex agents` and `--remote` cannot use `--no-daemon`.

Before handoff, verify both files, CLI `--version`, both `--help` commands, and pair source identity. Help does not prove model/tool operation. When safe, hand off before automated checks finish. Report verified absolute paths, build time, a manual check, and pending checks. After runtime edits, rebuild and copy both; never present old binaries as current. Get permission before replacing installed `codex`.
