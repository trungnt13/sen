# SEN conflict risks during an upstream rebase

Use this list to find possible conflicts, not to decide which change to keep. It is not a specification.

## Comparison point

Last incorporated commit: `9f2d2897b2c9c16699906f01b3ebda7f51503ec2`, 2026-12-16. Subject: Remove the redundant `Sandboxable` trait from tool runtimes (#68630).

Risk list as of 2026-12-16: upstream `9f2d2897b2` compared with SEN `fc4418316c`.
The paths and behavior can change. Compare both branches with their actual common ancestor.
Check callers and readers even if Git reports no conflict.

All paths are relative to `codex-rs/`.

## Removed features and retained interfaces

- **V1 agents.** SEN reads old configurations and saved conversations but does not register V1 tools.
  Upstream changes to the old resume handler can also affect suspended V2 children.
  Compare `core/src/tools/spec_plan.rs` with `core/src/agent/control/suspended.rs`.

- **Imports and hooks.** SEN removed external agent imports and configurable lifecycle hooks.
  New workspace dependencies can restore them. The remaining hook code supports `notify` and bundled cleanup.
  Check `Cargo.toml`, `hooks/src/registry.rs`, and `app-server-protocol/src/protocol/common.rs`.

- **Approvals and network access.** SEN retains configuration types without Guardian model review or the managed proxy runtime.
  A new caller can mistake a valid configuration for an available service. Requests that require Guardian fail.
  Check `core/src/guardian.rs` and `network-proxy/src/proxy.rs`.

- **Diagnostics.** SEN makes diagnostic capture optional in both the CLI and the Code Mode host.
  A new logging path can write data when capture is off. Conversation history is separate.
  Check `diagnostic_log_capture` in `core/src/config/mod.rs` and `code-mode-host/src/main.rs`.

## Providers, agents, and forks

- **Model routing.** SEN can bind a model to a provider. An unbound child model can use a different provider from its parent.
  A change to model selection can route a request to the wrong provider or break resume.
  Compare `models-manager/src/external_models.rs`, `core/src/config/external_model_provider.rs`, and `core/src/agent/control/spawn.rs`.

- **Child settings.** An explicit model can replace the role default without removing role constraints.
  If resolution order changes, the child can inherit the wrong effort, service tier, or context limit.
  Compare `core/src/agent/child_config.rs` with `core/src/agent/role.rs`.

- **Full history.** SEN rejects `fork_turns="all"` across providers or when either model uses a native runtime.
  A catalog entry can become inaccurate after a role override. Compare the advertised route with the final spawn check.
  See `core/src/agent/model_catalog.rs`, `core/src/agent/child_config.rs`, and `core/src/agent/history.rs`.

- **Native sessions.** Saved forks can transfer selected messages. A native Side chat starts with at most one completed parent exchange.
  A shared fork path can copy private runtime state or introduce old tool calls into the new session.
  Compare `core/src/handoff.rs` with `core/src/external_runtime/portable.rs`.

## Instructions and tools

- **Child instructions.** For spawned children, an empty `SUBAGENTS.md` clears global instructions. A missing file leaves them unchanged.
  A change to startup or reload can also replace project instructions or duplicate inherited text.
  Check `core/src/thread_manager.rs` and `core/src/agent/history.rs`.

- **Prompt assembly.** SEN filters selected Desktop sections and removes legacy `multi_agent_mode` blocks from model input.
  A new assembly path can bypass the filters. Applying them to storage can alter saved history.
  Check `app-server/src/request_processors/app_context_filter.rs` and `core/src/context_manager/normalize.rs`.

- **Skills.** SEN filters skills by role before it caches the list. An explicit `allow_implicit_invocation` overrides `disable-model-invocation`.
  A shared cache can show a child the skills of a different role.
  Check `config/src/skills_config.rs` and `skills/src/model.rs`.

- **Agent messages.** SEN sends new V2 messages as plaintext. Older records can contain encrypted messages.
  An upstream `with_encrypted()` marker can make a plaintext handler deliver ciphertext.
  Compare `core/src/tools/handlers/multi_agents_spec.rs` with `core/src/tools/handlers/multi_agents_v2/` and `core/src/thread_spawn.rs`.

- **Tool discovery.** Code Mode Only can defer built-in tools to search. Direct calls and nested calls use different tool lists.
  A new tool can disappear from both lists or replace a client tool with the same JavaScript name.
  Check `core/src/tools/spec_plan.rs` and `core/src/tools/spec_plan/deferred_builtins.rs`.

- **Thread waits.** The model supplies `reason` for `wait_threads`. The TUI reads the field. SEN removes it before dispatch to Desktop.
  A common adapter can send the field to Desktop or lose the reminder when a cell yields.
  Compare `core/src/tools/handlers/dynamic.rs`, `core/src/tools/handlers/mcp.rs`, and `core/src/tools/code_mode/`.

## Model requests and step boundaries

- **WebSockets.** A new ChatGPT session with incremental tools can connect without a warmup response ID.
  A turn can skip a speculative warmup before the worker commits to sending it. A race can lose the continuation or omit the initial tools.
  Compare `core/src/session/startup_prewarm.rs` with `core/src/client.rs`.

- **Apps startup.** Only the first matching client can use the replies that SEN fetches in advance.
  A change to request matching can give a thread the tool list for another account.
  Compare `codex-mcp/src/apps_startup.rs` with `rmcp-client/src/apps_prefetch.rs`.

- **System1.** SEN counts model steps, not transport retries or nested tool calls. A quiet wait can skip effort selection, not the model request.
  Clearing pending results before an accepted decision can hide earlier output. Check that quiet waits do not delay reassessment after System1 selects Max on Astra or Sol.
  Check `core/src/session/turn.rs`, `core/src/session/system1.rs`, `core/src/session/step_activation.rs`, and `core/src/tools/parallel.rs`.

- **Capacity errors.** Optional capacity waits apply to model requests and required compaction. Background compaction has a retry limit.
  A change to the retry loop can repeat completed tools or prevent cancellation.
  Check `core/src/responses_retry.rs` and `core/src/session/turn.rs`.

- **Context changes.** With native notes, `new_context` can reset the window without a summary.
  A pending background summary can replace the wrong history if the order of operations changes.
  Compare `core/src/compact_token_budget.rs`, `core/src/session/turn.rs`, and `core/src/session/async_compaction.rs`.

- **Child compaction.** Spawned children can use separate thresholds for background and post-turn compaction.
  A change to shared settings can apply these thresholds to the parent or to internal workers.
  Compare `core/src/config/mod.rs` with `core/src/session/turn_context.rs`.

## Saved history and client compatibility

- **SQLite migrations.** SEN uses `asm_thread_history_2.sqlite`, not the upstream `thread_history_1.sqlite`.
  Upstream migrations 10 and 11 conflict with SEN migrations. SEN uses 12 and 13 for those upstream changes.
  Check the database name in `state/src/sqlite.rs`. Compare migration numbers and checksums across branches in `state/thread_history_migrations/`.

- **Cold reads.** SEN can rebuild a history segment from its rollout before resume. A committed batch can be an incomplete rebuild.
  Resume can hide missing items. Compare SEN and stock reads before and after resume. Check forks and interrupted rebuilds.
  Check the source revision and SQLite checkpoint in `thread-store/src/local/rollout_lineage.rs`.

- **Transcript compatibility.** Clients opt in to `interAgentMessage` with `asmTranscript/enable` on each connection.
  A new event can bypass the filter for stock clients. A page with only hidden items can look like the end of history.
  Check `app-server/src/transcript_compat.rs`, `app-server/src/transport.rs`, `app-server/src/request_processors/thread_processor.rs`, and `tui/src/app_server_connection.rs`.

## Desktop and terminal UI

- **Desktop worktrees.** SEN handles `create_worktree` and `attach_worktree` on the thread host without moving the chat.
  If the Desktop client handles these calls instead, the working directory and available skills can change.
  Check `app-server/src/desktop_worktrees.rs`.

- **Thread permissions.** SEN keeps the permissions of each thread when a read omits settings.
  A switch or reconnect can apply the defaults or another thread’s permissions.
  Check `tui/src/app/session_lifecycle.rs` and `tui/src/app/reconnect.rs`.

- **Thread titles.** SEN generates titles in the background. A manual rename cancels the pending request.
  A late result can overwrite a manual title or rename the wrong thread after a switch.
  Check `tui/src/app/thread_title.rs`.

- **Voice.** A voice session can stay active after the user selects another thread.
  A late answer can appear in the visible thread or appear twice after replay.
  Compare `tui/src/app/voice_owner.rs` with `tui/src/app/realtime_delivery.rs`.

- **Composer.** With `multiline_enter`, plain Enter can insert a newline instead of sending the draft.
  If the editor checks only visible text, it can send a multiline paste by mistake.
  Check `tui/src/bottom_pane/chat_composer.rs`.

- **Transcript.** SEN can collapse tool output and let the user click text to quote it.
  After a change to row layout, the selected text can differ from the visible text.
  If the send handler ignores attached quotes, it can also scroll away from the quoted text.
  Check `tui/src/transcript_view/tool_groups.rs`, `tui/src/transcript_view/input.rs`, and `tui/src/chatwidget/input_flow.rs`.

## Build inputs and generated files

- **Dependencies and schemas.** The SEN workspace and protocol differ from upstream. A generated file can omit a fork change.
  Compare `Cargo.lock`, `core/config.schema.json`, and `app-server-protocol/schema/` with their source definitions.

- **Release targets.** SEN has separate Rust and V8 workflows. Upstream changes to targets or archive names can break the pairing.
  Compare `../.github/workflows/fork-rust-release.yml` with `../.github/workflows/fork-v8-release.yml`.
