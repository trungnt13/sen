# SEN conflict risks during an upstream rebase

Use this list to find possible conflicts, not to decide which change to keep. It is not a specification. The paths and risks can change.

## Comparison point

Last incorporated commit: `9f2d2897b2c9c16699906f01b3ebda7f51503ec2`, 2026-12-16. Subject: Remove the redundant `Sandboxable` trait from tool runtimes (#68630).

Risk list as of 2026-12-14: upstream `d2843febf9` compared with SEN `db13174359`. Check the common ancestor of the actual revisions. Compare the changes on both branches from that ancestor. A clean merge can still change behavior.

## Where to look

Paths start at `codex-rs/`.

- **Removed code.** Upstream can add callers for V1 agent tools, lifecycle hooks, Guardian review, or external imports. Check `Cargo.toml`, tool registration, and the callers. A config field or history reader does not imply an active runtime.
- **Models and forks.** Check `models-manager/` and `core/src/external_runtime/` when model selection changes. Follow the selected provider through spawn and resume. In `core/src/handoff.rs`, saved forks and native Side chats copy different history.
- **Model requests.** Changes in `core/src/client.rs` can affect WebSocket reuse, retries, and shared history. Compare the first request with a continuation. Check which instructions and tools each model receives.
- **System1.** In `core/src/session/`, compare `turn.rs`, `step_activation.rs`, and `system1.rs`. A retry is not a new step. A quiet wait can hide an earlier result if the code clears pending results before decision acceptance.
- **Tools.** Compare `core/src/tools/spec_plan.rs` with the handlers and Code Mode. Check direct and nested calls separately. Schema changes can restore encryption markers on plaintext agent messages or send wait reasons to Desktop.
- **History.** Compare migration numbers and checksums in `state/thread_history_migrations/`. Upstream migrations 10 and 11 became 12 and 13 in SEN. Check the cache name in `state/src/sqlite.rs`. A successful resume can hide a failure to read history with an empty cache.
- **Thread permissions.** In `tui/src/app/session_lifecycle.rs`, a thread read can omit settings. Check for changes that replace the thread's permissions with the defaults or another thread's permissions.
- **App-server and TUI.** Check `app-server/src/transcript_compat.rs` and `tui/src/app/` when thread routing or reconnect changes. Compare paginated history and live events with and without `asmTranscript/enable`. A filtered page can be empty before the end of history.
- **Generated files.** Check source changes before resolving conflicts in `Cargo.lock`, `core/config.schema.json`, or `app-server-protocol/schema/`. An upstream copy can omit SEN changes.
