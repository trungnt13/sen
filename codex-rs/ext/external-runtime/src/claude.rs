use crate::ClaudeToolBatch;
use crate::ExternalTurnFailure;
use crate::ExternalTurnOutcome;
use crate::InputBlock;
use crate::Prompt;
use crate::claude_batch::BATCH_HOOK;
use crate::claude_batch::BatchHook;
use crate::claude_batch::BatchStage;
use crate::claude_batch::ClaudeBatchDecision;
use crate::claude_batch::EffortChange;
use crate::claude_batch::post_tool_batch;
use crate::claude_batch::release_batch_hook;
use crate::claude_batch::reply_to_hook;
use crate::frames;
use crate::process::ExternalProcess;
use crate::process::STOP_TIMEOUT;
use crate::process::StderrPolicy;
use crate::process::TurnGuard;
use anyhow::Context;
use anyhow::Result;
use anyhow::bail;
use serde_json::Value;
use serde_json::json;
use std::collections::HashMap;
use std::collections::HashSet;
use std::io::Write;
use std::path::PathBuf;
use std::time::Duration;
use tokio::process::Command;
use tokio::sync::mpsc;
use tokio::sync::oneshot;
use tokio::sync::watch;
use tokio::time::Instant;
use tokio::time::sleep_until;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

/// `Fork` is an unsaved native copy of `parent` up to and including message `at`, under `id`;
/// it cannot resume after its process ends.
pub enum ClaudeSession {
    New {
        id: String,
    },
    NewTemporary {
        id: String,
    },
    Resume {
        id: String,
    },
    Fork {
        parent: String,
        at: String,
        id: String,
    },
}

/// Selects Claude startup policy for a chat or a spawned child.
pub enum ClaudeSessionKind {
    Chat,
    Child,
}

pub(super) enum IdleFrame {
    Metadata,
    BackgroundStart,
    Activity,
}

pub(super) enum ClaudeShutdown {
    Normal,
    Retire,
}

pub const CLAUDE_AUTO_COMPACT_RANGE: std::ops::RangeInclusive<i64> = 100_000..=1_000_000;
/// Larger windows require extended context mode.
pub const CLAUDE_STANDARD_CONTEXT_WINDOW: i64 = 200_000;

pub struct ClaudeOptions {
    /// Counts host steering submissions not yet acknowledged by native replay echoes.
    /// Increment before enqueueing steering; the driver decrements after consumption.
    pub queued_input_count: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    pub executable: PathBuf,
    pub cwd: PathBuf,
    pub model: String,
    pub effort: Option<String>,
    pub enable_step_effort: bool,
    /// Let SEN manage rollover for a recoverable native conversation.
    pub enable_context_rollover: bool,
    /// Native compaction window, not the model's maximum context capacity.
    pub auto_compact_window: Option<i64>,
    pub system_prompt: String,
    pub session_kind: ClaudeSessionKind,
    pub session: ClaudeSession,
    pub bridge_directory: PathBuf,
}

pub(crate) struct ClaudeDriver {
    pub(super) process: ExternalProcess,
    pub(super) compaction_instructions: watch::Sender<Option<String>>,
    _system_prompt_file: tempfile::NamedTempFile,
    session_id: String,
    usable: bool,
    failure_result: Option<Value>,
    reconciled_failure: bool,
    mid_turn_delivery: watch::Sender<bool>,
    queued_input_count: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    // Native reports this level per process; live tasks can start another native turn.
    pub(super) background_work: bool,
    pub(super) transcript_uncertain: bool,
    pub(super) first_frame: Option<Value>,
    active_agents: HashMap<String, Option<String>>,
    // Last top-level assistant message of the latest turn, for pinned native forks.
    last_assistant_uuid: Option<String>,
    pub(super) per_turn_effort_active: Option<bool>,
    initialized: bool,
    pub(super) step_effort_enabled: bool,
    pub(super) context_rollover_enabled: bool,
}

fn execution_abort_reason(result: &Value) -> Option<&str> {
    if result.get("is_error").and_then(Value::as_bool) == Some(true)
        && result.get("subtype").and_then(Value::as_str) == Some("error_during_execution")
    {
        result.get("terminal_reason").and_then(Value::as_str)
    } else {
        None
    }
}

fn result_user_uuids(result: &Value) -> Result<Vec<&str>> {
    let primary = match &result["user_message_uuid"] {
        Value::Null => None,
        Value::String(id) => Some(id.as_str()),
        _ => bail!("Claude returned an invalid primary input ID"),
    };
    if result["user_message_uuids"].is_null() {
        return Ok(primary.into_iter().collect());
    }
    let ids = result["user_message_uuids"]
        .as_array()
        .filter(|ids| ids.len() <= 64)
        .context("Claude returned an invalid list of consumed input IDs")?;
    let ids = ids
        .iter()
        .map(Value::as_str)
        .collect::<Option<Vec<_>>>()
        .context("Claude returned an invalid consumed input ID")?;
    anyhow::ensure!(
        primary.is_none_or(|id| ids.contains(&id)),
        "Claude result omitted its primary input from its list of consumed input"
    );
    Ok(ids)
}

pub(super) fn is_session_writes_lost(frame: &Value) -> bool {
    frame["type"] == "system" && frame["subtype"] == "session_writes_lost"
}

impl ClaudeDriver {
    #[tracing::instrument(skip_all)]
    pub async fn spawn(options: ClaudeOptions) -> Result<Self> {
        if !cfg!(any(target_os = "linux", target_os = "macos")) {
            bail!("Claude runtime currently supports Linux and macOS only");
        }
        if let Some(window) = options.auto_compact_window {
            anyhow::ensure!(
                CLAUDE_AUTO_COMPACT_RANGE.contains(&window),
                "Claude auto-compaction window must be between 100000 and 1000000 tokens"
            );
        }
        if matches!(
            options.session,
            ClaudeSession::New { .. } | ClaudeSession::Resume { .. }
        ) && std::env::var("CLAUDE_CODE_SKIP_PROMPT_HISTORY").is_ok_and(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        }) {
            bail!(
                "Saved Claude chats require native transcripts. Unset CLAUDE_CODE_SKIP_PROMPT_HISTORY or use a temporary chat."
            );
        }
        let temporary = matches!(options.session, ClaudeSession::NewTemporary { .. });
        let (session_id, session_flag, fork_parent) = match options.session {
            ClaudeSession::New { id } | ClaudeSession::NewTemporary { id } => {
                (id, "--session-id", None)
            }
            ClaudeSession::Resume { id } => (id, "--resume", None),
            ClaudeSession::Fork { parent, at, id } => (id, "--session-id", Some((parent, at))),
        };
        Uuid::parse_str(&session_id).context("Claude session ID must be a UUID")?;
        let mut command = Command::new(options.executable);
        if temporary {
            command.arg("--no-session-persistence");
        }
        if let Some((parent, at)) = fork_parent {
            Uuid::parse_str(&parent).context("Claude parent session ID must be a UUID")?;
            Uuid::parse_str(&at).context("Claude fork message ID must be a UUID")?;
            // The native cutoff pins the fork; Claude refuses to start if `at` is not in the chain.
            command
                .arg("--resume")
                .arg(parent)
                .arg("--resume-session-at")
                .arg(at)
                .args(["--fork-session", "--no-session-persistence"]);
        }
        // Keep login in the official CLI, without accidental API-key or cloud-provider billing.
        for name in [
            "ANTHROPIC_API_KEY",
            "ANTHROPIC_AUTH_TOKEN",
            "ANTHROPIC_BASE_URL",
            "ANTHROPIC_PROFILE",
            "CLAUDE_CODE_RESUME_INTERRUPTED_TURN",
            "CLAUDE_CODE_EXIT_AFTER_STOP_DELAY",
            "CURSOR_API_KEY",
            "CLAUDE_CODE_USE_BEDROCK",
            "CLAUDE_CODE_USE_VERTEX",
            "CLAUDE_CODE_USE_FOUNDRY",
            "CLAUDE_CODE_USE_ANTHROPIC_AWS",
            "CLAUDE_CODE_USE_ANTHROPIC_GOOGLE_CLOUD",
            "CLAUDE_CODE_USE_MANTLE",
        ] {
            command.env_remove(name);
        }
        command
            // Official SDK opt-in: idle follows held-back results and native background agents.
            .env("CLAUDE_CODE_SDK_READS_SESSION_STATE", "1")
            .env("CLAUDE_CODE_STARTUP_FAILURE_RESULTS", "1")
            .env("CLAUDE_CODE_DISABLE_DEFERRED_TOOL_RESUME", "1")
            .env("CLAUDE_AGENT_SDK_DISABLE_BUILTIN_AGENTS", "1")
            .env("CLAUDE_CODE_DISABLE_MODEL_ACCESS_FALLBACK", "1")
            .current_dir(options.cwd)
            .args([
                "-p",
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
            ])
            .args([
                "--verbose",
                "--include-partial-messages",
                "--replay-user-messages",
                "--await-initialize",
                "--initialize-fields=settings,disallowedTools",
            ])
            // Run in native bypass mode. Native deny rules and managed policy still apply;
            // no permission host is attached, so anything that still prompts is denied.
            .arg("--dangerously-skip-permissions")
            .args(["--permission-prompts", "none"])
            .arg("--model")
            .arg(options.model)
            .arg(session_flag)
            .arg(&session_id);
        let directory = options.bridge_directory;
        command
            // An empty --tools also rejects plugin tools. Select, then deny, one built-in.
            .args([
                "--tools",
                "ToolSearch",
                "--disable-slash-commands",
                "--strict-mcp-config",
            ])
            .args([
                "--mcp-config",
                r#"{"mcpServers":{}}"#,
                "--setting-sources",
                "",
            ])
            .env("SEN_NATIVE_DESCRIPTOR", directory.join("descriptor.json"))
            .env("SEN_NATIVE_EXE", std::env::current_exe()?);
        let mut flag_env = serde_json::Map::new();
        for name in [
            "CLAUDE_CODE_DISABLE_CLAUDE_MDS",
            "CLAUDE_CODE_DISABLE_AUTO_MEMORY",
            "CLAUDE_CODE_DISABLE_BUNDLED_SKILLS",
            "CLAUDE_CODE_DISABLE_GIT_INSTRUCTIONS",
            "DISABLE_TELEMETRY",
        ] {
            command.env(name, "1");
            flag_env.insert(name.to_owned(), json!("1"));
        }
        let mut flag_settings = json!({
            "disableClaudeAiConnectors": true,
            "syncClaudeAiSkills": false,
            "syncClaudeAiPlugins": false,
            "autoMemoryEnabled": false,
            "spinnerTipsEnabled": false,
            "enabledPlugins": {
                "cc-plugin-agents-md@builtin": false,
                "cc-plugin-flag-gate@builtin": false,
                "cc-plugin-flag@builtin": false,
                "cc-plugin-verbs@builtin": false,
                "cc-plugin-plugin-authoring@builtin": false,
                "cc-plugin-mods-guide@builtin": false,
                "cc-plugin-tips@builtin": false,
                "cc-plugin-you-should-know@builtin": false,
                "cc-plugin-privacy@builtin": false,
                "cc-plugin-telemetry@builtin": false,
            },
            "attribution": {"commit": "", "pr": ""},
        });
        if matches!(options.session_kind, ClaudeSessionKind::Child) {
            command
                .args(["--system-prompt-snapshot", "off"])
                .env("FORCE_PROMPT_CACHING_5M", "1");
            flag_env.insert("FORCE_PROMPT_CACHING_5M".to_owned(), json!("1"));
        }
        let mut system_prompt_file = tempfile::NamedTempFile::new_in(&directory)
            .context("creating Claude system prompt file")?;
        system_prompt_file
            .write_all(options.system_prompt.as_bytes())
            .context("writing Claude system prompt file")?;
        command
            .arg("--system-prompt-file")
            .arg(system_prompt_file.path());
        if let Some(window) = options.auto_compact_window {
            if window <= CLAUDE_STANDARD_CONTEXT_WINDOW {
                command.env("CLAUDE_CODE_DISABLE_1M_CONTEXT", "1");
                flag_env.insert("CLAUDE_CODE_DISABLE_1M_CONTEXT".to_owned(), json!("1"));
            }
            let window = window.to_string();
            command.env("CLAUDE_CODE_AUTO_COMPACT_WINDOW", &window);
            flag_env.insert("CLAUDE_CODE_AUTO_COMPACT_WINDOW".to_owned(), json!(window));
            command.arg("--autocompact").arg(window);
        }
        let context_rollover_enabled = options.enable_context_rollover && !temporary;
        if context_rollover_enabled {
            // Also forbid reactive summaries after an API context-limit error.
            command.env("DISABLE_COMPACT", "1");
            flag_env.insert("DISABLE_COMPACT".to_owned(), json!("1"));
        }
        flag_settings["env"] = json!(flag_env);
        let plugin_path = directory
            .to_str()
            .context("Claude bridge path must be UTF-8")?;
        if let Some(effort) = options.effort {
            command.arg("--effort").arg(effort);
        }
        options
            .queued_input_count
            .store(/*val*/ 0, std::sync::atomic::Ordering::SeqCst);
        let mut driver = Self {
            process: ExternalProcess::spawn(
                command,
                frames::FramePolicy::ClaudeImages,
                StderrPolicy::CaptureTail,
            )
            .context("starting official Claude CLI")?,
            _system_prompt_file: system_prompt_file,
            compaction_instructions: watch::channel(/*init*/ None).0,
            session_id,
            usable: true,
            failure_result: None,
            reconciled_failure: false,
            mid_turn_delivery: watch::channel(false).0,
            queued_input_count: options.queued_input_count,
            background_work: false,
            transcript_uncertain: false,
            first_frame: None,
            active_agents: HashMap::new(),
            last_assistant_uuid: None,
            per_turn_effort_active: None,
            initialized: false,
            step_effort_enabled: options.enable_step_effort,
            context_rollover_enabled,
        };
        // Initialization runs bridge registration without submitting user input for inference.
        let initialized = timeout(Duration::from_secs(/*secs*/ 60), async {
            let id = Uuid::new_v4().to_string();
            let mut request = json!({
                "subtype": "initialize",
                "settings": flag_settings,
                "disallowedTools": ["ToolSearch"],
                "plugins": [{"type": "local", "path": plugin_path}],
                "hooks": {"SessionStart": [{"matcher": "compact",
                    "hookCallbackIds": [crate::claude_compaction::COMPACTION_HOOK], "timeout": 10}]},
            });
            if driver.tool_batch_hook_enabled() {
                request["hooks"]["PostToolBatch"] = json!([{"hookCallbackIds": [BATCH_HOOK], "timeout": 10}]);
            }
            driver
                .process
                .write_frame(json!({
                    "type": "control_request", "request_id": id, "request": request,
                }))
                .await?;
            let frame = driver
                .process
                .frames
                .recv()
                .await
                .context("Claude closed during initialization")??;
            if frame["type"] == "result"
                && frame["subtype"] == "error_during_execution"
                && let Some(reason) = frame["startup_failure_reason"].as_str()
                && !reason.is_empty()
                && reason.len() <= 80
                && reason.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
            {
                bail!("Claude refused startup: {reason}");
            }
            anyhow::ensure!(
                frame["type"] == "control_response"
                    && frame["response"]["request_id"] == id
                    && frame["response"]["subtype"] == "success",
                "Claude did not confirm isolated initialization"
            );
            let init = &frame["response"]["response"];
            for receipt in [
                "settings_applied",
                "disallowed_tools_applied",
                "plugins_applied",
            ] {
                anyhow::ensure!(
                    init[receipt] == true,
                    "Claude did not confirm {receipt}; check the CLI version and plugin policy"
                );
            }
            anyhow::ensure!(
                init["resumes_deferred_tool"] != true,
                "Claude resumed a deferred tool before input"
            );
            driver
                .process
                .record_cli_version(&init["claude_code_version"]);
            Ok::<(), anyhow::Error>(())
        })
        .await
        .context("Claude initialization timed out")
        .and_then(std::convert::identity);
        if let Err(error) = initialized {
            driver.process.kill().await;
            return Err(error).context(
                "Claude initialization failed; check that Claude Code is 2.1.354 or newer",
            );
        }
        Ok(driver)
    }

    /// Whether native background tasks were live at the last observed frame.
    pub fn has_background_work(&self) -> bool {
        self.background_work
    }

    /// Final top-level assistant message of the latest turn; a fork at it excludes later turns.
    pub fn fork_point(&self) -> Option<&str> {
        self.last_assistant_uuid.as_deref()
    }

    pub fn subscribe_mid_turn_delivery(&self) -> watch::Receiver<bool> {
        self.mid_turn_delivery.subscribe()
    }

    /// These bounded diagnostics can contain private information.
    /// Save them only when private diagnostic capture is enabled.
    pub fn diagnostic_snapshot(&self) -> Value {
        let mut snapshot = self.process.diagnostic_snapshot(&self.failure_result);
        snapshot["per_turn_effort_active"] = json!(self.per_turn_effort_active);
        snapshot
    }

    /// Change effort without replacing the native process or conversation.
    #[tracing::instrument(skip_all)]
    pub async fn set_effort(&mut self, effort: Option<String>) -> Result<()> {
        anyhow::ensure!(
            self.usable && !self.background_work,
            "Claude effort can change only after a clean idle turn"
        );
        self.usable = false;
        let mut guard = TurnGuard {
            pid: self.process.child.id(),
            armed: true,
            marker: self.process.marker.clone(),
            birth: self.process.birth,
        };
        let result = timeout(Duration::from_secs(/*secs*/ 15), async {
            let mut change = EffortChange::new(effort);
            self.process.write_frame(change.request()).await?;
            loop {
                let frame = self
                    .process
                    .frames
                    .recv()
                    .await
                    .context("Claude closed during effort change")??;
                self.observe_session_frame(&frame)?;
                let frame = self.failure_result.insert(frame);
                if frame["type"] == "control_response"
                    && frame["response"]["request_id"] == change.id
                {
                    if change.confirmed(&frame["response"])? {
                        break;
                    }
                    self.process.write_frame(change.request()).await?;
                    continue;
                }
                anyhow::ensure!(
                    frame["type"] == "control_response"
                        || frame["type"] == "command_lifecycle"
                        || is_session_writes_lost(frame)
                        || (frame["type"] == "system"
                            && matches!(
                                frame["subtype"].as_str(),
                                Some("per_turn_effort_changed" | "background_tasks_changed")
                            )),
                    "Claude emitted unexpected activity during effort change"
                );
                anyhow::ensure!(
                    !self.background_work && !self.transcript_uncertain,
                    "Claude left the clean idle boundary during its effort change"
                );
            }
            Ok::<(), anyhow::Error>(())
        })
        .await
        .context("Claude effort change timed out")
        .and_then(std::convert::identity);
        if result.is_ok() {
            self.usable = true;
            self.failure_result = None;
        } else {
            self.process.kill().await;
        }
        guard.armed = false;
        result
    }

    #[tracing::instrument(skip_all)]
    pub(super) async fn run_turn(
        &mut self,
        prompt: &Prompt,
        events: mpsc::Sender<Value>,
        cancel: CancellationToken,
        steering: Option<crate::SteeringReceiver>,
        batches: Option<mpsc::Sender<ClaudeToolBatch>>,
        before_write: impl FnOnce() -> Result<()> + Send,
    ) -> Result<ExternalTurnOutcome> {
        if !self.usable {
            bail!("Claude session requires explicit recovery after an unfinished turn");
        }
        if cancel.is_cancelled() {
            bail!("Claude turn cancelled before submission");
        }
        validate_prompt(prompt)?;
        self.usable = false;
        self.failure_result = None;
        self.last_assistant_uuid = None;
        let mut guard = TurnGuard {
            pid: self.process.child.id(),
            armed: true,
            marker: self.process.marker.clone(),
            birth: self.process.birth,
        };
        let user_message_uuid = Uuid::new_v4().to_string();
        let result = async {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    bail!("Claude turn cancelled during submission; explicit recovery is required");
                }
                result = async {
                    before_write()?;
                    self.process.write_frame(user_frame(prompt, &user_message_uuid)).await
                } => result?,
            }
            self.read_result(&events, cancel, &user_message_uuid, steering, batches)
                .await
        }
        .await;
        if result.is_ok() {
            self.usable = true;
        }
        if !self.usable {
            // Preserve the original turn error even if cleanup fails.
            self.process.kill().await;
        }
        guard.armed = false;
        result
    }

    #[tracing::instrument(skip_all)]
    pub(super) async fn read_result(
        &mut self,
        events: &mpsc::Sender<Value>,
        cancel: CancellationToken,
        user_message_uuid: &str,
        mut steering: Option<crate::SteeringReceiver>,
        batches: Option<mpsc::Sender<ClaudeToolBatch>>,
    ) -> Result<ExternalTurnOutcome> {
        self.reconciled_failure = false;
        let mut pending_result = None;
        let mut latest_command = user_message_uuid.to_owned();
        let mut commands = HashSet::new();
        if !user_message_uuid.is_empty() {
            commands.insert(latest_command.clone());
        }
        let mut submitted_commands = commands.clone();
        let mut latest_command_succeeded = false;
        let mut cancelled_commands = HashSet::new();
        let mut queued_steering = HashSet::new();
        let mut steering_order = Vec::<String>::new();
        let mut withdrawals = HashMap::new();
        let mut withdrawn = HashSet::new();
        let mut interrupt_id = None;
        let mut interrupt_deadline = None;
        let mut interrupt_acknowledged = false;
        let mut interrupted_commands = HashSet::new();
        let mut authentication_error = false;
        let mut tool_work_observed = false;
        let mut pending_failure = None;
        let mut failure_deadline = None;
        let mut context_stop_deadline = None;
        let mut stopped_for_context_reset = false;
        let mut idle = false;
        let mut batch_hook: Option<BatchHook> = None;
        // Keep UUIDs for echo suppression after a notice leaves the native queue.
        let mut status_queued = HashMap::<String, bool>::new();

        loop {
            if idle
                && interrupt_id.is_none()
                && pending_failure.is_none()
                && !cancelled_commands.is_empty()
            {
                bail!(
                    "Claude cancelled submitted input without a SEN interrupt; explicit recovery is required"
                );
            }
            if interrupt_id.is_none()
                && batch_hook.is_none()
                && idle
                && commands.is_empty()
                && (steering_order.is_empty() || latest_command_succeeded)
                && (pending_failure.is_none()
                    || (self.active_agents.is_empty()
                        && !self.background_work
                        && (pending_failure == Some(ExternalTurnFailure::UsageLimit)
                            || cancelled_commands.contains(user_message_uuid))))
                && (pending_result.is_some() || user_message_uuid.is_empty())
                && steering
                    .as_mut()
                    .is_none_or(crate::SteeringReceiver::close_at_idle)
            {
                self.reconciled_failure = pending_failure.is_some();
                return Ok(ExternalTurnOutcome {
                    result: pending_result.take(),
                    interrupted: false,
                    stopped_for_context_reset,
                    submitted_steering_count: steering_order.len(),
                    failure: pending_failure,
                });
            }

            let deadline = interrupt_deadline
                .or(failure_deadline)
                .or(context_stop_deadline)
                .or(batch_hook.as_ref().map(|hook| hook.deadline));
            let frame = tokio::select! {
                biased;
                _ = cancel.cancelled(), if interrupt_id.is_none() => {
                    if pending_failure.is_some() {
                        bail!("Claude provider failure cleanup was cancelled before idle; explicit recovery is required");
                    }
                    let request_id = Uuid::new_v4().to_string();
                    let deadline = Instant::now() + STOP_TIMEOUT;
                    // Withdraw our unread inputs without dropping unnumbered native task
                    // notifications. All writes share the Stop deadline.
                    for id in steering_order.iter().rev().filter(|id| queued_steering.contains(*id))
                        .chain(status_queued.iter().filter_map(|(id, queued)| queued.then_some(id)))
                    {
                        let withdraw = Uuid::new_v4().to_string();
                        tokio::time::timeout_at(deadline, self.process.write_frame(json!({
                            "type":"control_request", "request_id":withdraw,
                            "request":{"subtype":"cancel_async_message", "message_uuid":id}
                        }))).await.context("Claude queued input withdrawal timed out")??;
                        withdrawals.insert(withdraw, id.clone());
                    }
                    tokio::time::timeout_at(deadline, self.process.write_frame(json!({
                        "type":"control_request", "request_id":request_id,
                        "request":{"subtype":"interrupt"}
                    }))).await.context("Claude interrupt submission timed out")??;
                    if let Some(hook) = batch_hook.take() {
                        tokio::time::timeout_at(deadline, release_batch_hook(&mut self.process, &hook.id))
                            .await.context("Claude interrupted hook release timed out")??;
                    }
                    interrupt_id = Some(request_id);
                    interrupt_deadline = Some(deadline);
                    idle = false;
                    continue;
                }
                _ = async {
                    if let Some(deadline) = deadline {
                        sleep_until(deadline).await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                } => {
                    if pending_failure.is_some() {
                        bail!("Claude provider failure did not reach a confirmed idle boundary");
                    }
                    if batch_hook.is_some() {
                        bail!("Claude did not finish its tool-batch decision before the hook deadline");
                    }
                    if context_stop_deadline.is_some() && interrupt_id.is_none() {
                        bail!("Claude did not confirm an idle context reset boundary");
                    }
                    bail!("Claude interrupt acknowledgement and idle timed out");
                },
                prompt = async {
                    match steering.as_mut() {
                        Some(receiver) => receiver.recv().await,
                        None => std::future::pending().await,
                    }
                }, if interrupt_id.is_none() && pending_failure.is_none() && context_stop_deadline.is_none() && !self.transcript_uncertain => {
                    let prompt = match prompt {
                        crate::steering::SteeringInput::Prompt(prompt) => prompt,
                        crate::steering::SteeringInput::Cancelled => continue,
                        crate::steering::SteeringInput::Closed => { steering = None; continue; },
                    };
                    if !*self.mid_turn_delivery.borrow() {
                        bail!("Claude steering was submitted without command lifecycle support");
                    }
                    let command_uuid = Uuid::new_v4().to_string();
                    queued_steering.insert(command_uuid.clone());
                    steering_order.push(command_uuid.clone());
                    // No Send now or interrupt: native queues the message and folds it in at
                    // its next tool boundary, so running tools finish instead of being rejected.
                    // Persisted input is never replayed if the write fails partway through.
                    timeout(STOP_TIMEOUT, self.process.write_frame(user_frame(&prompt, &command_uuid)))
                    .await
                    .context("Claude steering submission timed out")??;
                    commands.insert(command_uuid.clone());
                    submitted_commands.insert(command_uuid.clone());
                    latest_command = command_uuid;
                    latest_command_succeeded = false;
                    pending_result = None;
                    idle = false;
                    continue;
                }
                frame = async {
                    match self.first_frame.take() {
                        Some(frame) => Ok(frame),
                        None => self.process.frames.recv().await.context("Claude stream reader stopped")?,
                    }
                } => match frame {
                    Ok(frame) => frame,
                    Err(error) if error.is::<frames::StdoutClosed>() => {
                        let Some(status) = self.process.wait_for_exit().await else {
                            return Err(error);
                        };
                        // Claude traps these signals and exits with 128 plus the signal number.
                        let signal = match status.code() {
                            Some(129) => ", SIGHUP",
                            Some(143) => ", SIGTERM",
                            _ => "",
                        };
                        return Err(error.context(format!(
                            "Claude exited unexpectedly ({status}{signal})"
                        )));
                    }
                    Err(error) => return Err(error),
                },
                decision = async {
                    match batch_hook.as_mut().map(|hook| &mut hook.stage) {
                        Some(BatchStage::Decide(reply)) => reply.await.unwrap_or(ClaudeBatchDecision::Continue),
                        _ => std::future::pending().await,
                    }
                } => {
                    let hook = batch_hook.as_mut().context("missing Claude tool-batch hook")?;
                    match decision {
                        ClaudeBatchDecision::ChangeEffort(effort) if self.can_change_step_effort() => {
                            hook.stage = BatchStage::Change(EffortChange::new(Some(effort)));
                            hook.send(&mut self.process).await?;
                        }
                        ClaudeBatchDecision::StopForContextReset if self.can_stop_for_context_reset()
                            && queued_steering.is_empty() && !status_queued.values().any(|queued| *queued)
                            && steering.as_mut().is_none_or(crate::SteeringReceiver::close_at_idle) => {
                            context_stop_deadline = Some(Instant::now() + STOP_TIMEOUT);
                            reply_to_hook(&mut self.process, &hook.id, json!({
                                "continue": false, "stopReason": "SEN is starting a fresh context window."
                            })).await?;
                            batch_hook = None;
                        }
                        ClaudeBatchDecision::Continue | ClaudeBatchDecision::ChangeEffort(_) | ClaudeBatchDecision::StopForContextReset => {
                            release_batch_hook(&mut self.process, &hook.id).await?;
                            if let Some(hook) = batch_hook.take() && matches!(decision, ClaudeBatchDecision::Continue) {
                                let _ = hook.applied.send(());
                            }
                        }
                    }
                    continue;
                }
            };
            self.observe_session_frame(&frame)?;
            let handled = self.compaction_hook(&frame).await?;
            self.process.send_warnings(events).await?;
            if handled || is_session_writes_lost(&frame) {
                continue;
            }
            if self.tool_batch_hook_enabled()
                && let Some((id, input)) = post_tool_batch(&frame)
            {
                let tool_count = input["tool_calls"].as_array().map_or(0, Vec::len);
                let can_change_effort = self.can_change_step_effort();
                let can_stop_for_context_reset = self.can_stop_for_context_reset()
                    && queued_steering.is_empty()
                    && !status_queued.values().any(|queued| *queued);
                if tool_count != 0
                    && !idle
                    && !user_message_uuid.is_empty()
                    && commands.iter().any(|id| submitted_commands.contains(id))
                    && pending_result.is_none()
                    && pending_failure.is_none()
                    && interrupt_id.is_none()
                    && context_stop_deadline.is_none()
                    && batch_hook.is_none()
                    && input["agent_id"].is_null()
                    && frame["parent_tool_use_id"].is_null()
                    && (can_change_effort || can_stop_for_context_reset)
                    && let Some(slot) = batches.as_ref().and_then(|tx| tx.try_reserve().ok())
                {
                    let (reply, decision) = oneshot::channel();
                    let (applied, acknowledgement) = oneshot::channel();
                    slot.send(ClaudeToolBatch {
                        tool_count,
                        can_change_effort,
                        can_stop_for_context_reset,
                        reply,
                        applied: acknowledgement,
                    });
                    batch_hook = Some(BatchHook {
                        id: id.to_owned(),
                        // Expire before Claude's 10-second callback timeout.
                        deadline: Instant::now() + Duration::from_secs(/*secs*/ 8),
                        stage: BatchStage::Decide(decision),
                        applied,
                    });
                    continue;
                }
                release_batch_hook(&mut self.process, id).await?;
                continue;
            }
            if let Some(hook) = batch_hook.as_mut() {
                // The CLI can emit settings or task updates between the callback's receipts.
                if frame["type"] == "control_response" {
                    let receipt = &frame["response"];
                    if let BatchStage::Change(change) = &mut hook.stage
                        && receipt["request_id"] == change.id
                    {
                        anyhow::ensure!(
                            self.can_change_step_effort(),
                            "Claude left the eligible step boundary during the effort change"
                        );
                        if change.confirmed(receipt)? {
                            let id = Uuid::new_v4().to_string();
                            status_queued.insert(id.clone(), /*v*/ true);
                            commands.insert(id.clone());
                            hook.stage = BatchStage::Queue(id);
                        }
                        hook.send(&mut self.process).await?;
                    }
                    continue;
                }
                if frame["type"] == "control_cancel_request" && frame["request_id"] == hook.id {
                    bail!("Claude cancelled the tool-batch hook before activation");
                }
                if let BatchStage::Queue(id) = &hook.stage
                    && frame["type"] == "command_lifecycle"
                    && frame["command_uuid"] == *id
                    && frame["state"] == "queued"
                {
                    anyhow::ensure!(
                        self.can_change_step_effort(),
                        "Claude left the eligible step boundary before activation"
                    );
                    let hook = batch_hook
                        .take()
                        .context("missing queued Claude tool-batch hook")?;
                    release_batch_hook(&mut self.process, &hook.id).await?;
                    let _ = hook.applied.send(());
                    continue;
                }
                anyhow::ensure!(
                    frame["type"] != "result"
                        && !(frame["type"] == "stream_event"
                            && frame["event"]["type"] == "message_start"
                            && frame["parent_tool_use_id"].is_null())
                        && !(frame["type"] == "system"
                            && frame["subtype"] == "session_state_changed"
                            && frame["state"] == "idle"),
                    "Claude resumed or ended the turn while its step effort update was pending"
                );
            }
            if frame["type"] == "user"
                && frame["uuid"]
                    .as_str()
                    .is_some_and(|id| status_queued.contains_key(id))
            {
                continue;
            }
            if frame["type"] == "user"
                && frame["uuid"]
                    .as_str()
                    .is_some_and(|id| queued_steering.remove(id))
            {
                self.queued_input_count
                    .fetch_sub(/*val*/ 1, std::sync::atomic::Ordering::SeqCst);
            }
            let tool_block = |block: &Value| {
                matches!(
                    block.get("type").and_then(Value::as_str),
                    Some("tool_use" | "server_tool_use" | "tool_result")
                )
            };
            let tool_work = frame
                .pointer("/message/content")
                .and_then(Value::as_array)
                .is_some_and(|blocks| blocks.iter().any(tool_block))
                || frame
                    .pointer("/event/content_block")
                    .is_some_and(tool_block)
                || matches!(
                    frame.get("type").and_then(Value::as_str),
                    Some("tool_progress" | "tool_use_summary")
                )
                || frame
                    .get("parent_tool_use_id")
                    .is_some_and(|id| !id.is_null())
                || (frame.get("type").and_then(Value::as_str) == Some("system")
                    && frame.get("subtype").and_then(Value::as_str) == Some("task_started"));
            tool_work_observed |= tool_work;
            if frame.get("type").and_then(Value::as_str) == Some("command_lifecycle")
                && let Some(id) = frame.get("command_uuid").and_then(Value::as_str)
                && (submitted_commands.contains(id) || status_queued.contains_key(id))
            {
                let state = frame.get("state").and_then(Value::as_str);
                if matches!(state, Some("started" | "cancelled" | "completed"))
                    && let Some(queued) = status_queued.get_mut(id)
                {
                    *queued = false;
                }
                match state {
                    Some("cancelled") => {
                        cancelled_commands.insert(id.to_owned());
                        commands.remove(id);
                    }
                    Some("completed") => {
                        commands.remove(id);
                        if id == latest_command {
                            latest_command_succeeded = true;
                        }
                    }
                    Some("discarded" | "refused") => {
                        if status_queued.contains_key(id) {
                            bail!("Claude did not accept the step effort wake input");
                        }
                        self.failure_result = Some(frame);
                        bail!(
                            "Claude did not accept submitted input; explicit recovery is required"
                        );
                    }
                    _ => {}
                }
            }
            if frame.get("type").and_then(Value::as_str) == Some("control_request") {
                self.failure_result = Some(frame.clone());
                if let Some(request_id) = frame.get("request_id").and_then(Value::as_str) {
                    self.process.write_frame(json!({
                        "type": "control_response",
                        "response": {
                            "subtype": "error",
                            "request_id": request_id,
                            "error": "SEN does not provide a Claude permission or control callback",
                        }
                    }))
                    .await
                    .context("refusing unsupported Claude control request")?;
                }
                bail!(
                    "Claude requested an unsupported approval or control callback; no permission was granted"
                );
            }
            if frame["type"] == "control_response"
                && let Some(request) = frame["response"]["request_id"].as_str()
                && let Some(id) = withdrawals.remove(request)
            {
                let response = &frame["response"];
                let receipt = &response["response"];
                anyhow::ensure!(
                    response["subtype"] == "success"
                        && receipt["message_uuid"] == id
                        && receipt["cancelled"].is_boolean(),
                    "Claude did not confirm the disposition of queued input"
                );
                if receipt["cancelled"] == true && !status_queued.contains_key(&id) {
                    withdrawn.insert(id);
                }
                continue;
            }
            if frame.get("type").and_then(Value::as_str) == Some("control_response")
                && let Some(response) = frame.get("response")
                && interrupt_id.as_deref().is_some_and(|id| {
                    response.get("request_id").and_then(Value::as_str) == Some(id)
                })
            {
                if response.get("subtype").and_then(Value::as_str) != Some("success") {
                    self.failure_result = Some(frame);
                    bail!("Claude refused the interrupt request");
                }
                // Queued commands survive interrupt. UUID-stamped inputs make the
                // native acknowledgement report them instead of silently omitting them.
                if !response
                    .pointer("/response/still_queued")
                    .and_then(Value::as_array)
                    .is_some_and(Vec::is_empty)
                {
                    self.failure_result = Some(frame);
                    bail!("Claude interrupt did not confirm an empty input queue");
                }
                if response
                    .pointer("/response/cancelled")
                    .is_some_and(|ids| !ids.as_array().is_some_and(Vec::is_empty))
                {
                    self.failure_result = Some(frame);
                    bail!("Claude unexpectedly removed queued input on interrupt");
                }
                interrupt_acknowledged = true;
            }
            if frame.get("type").and_then(Value::as_str) == Some("system") {
                let subtype = frame.get("subtype").and_then(Value::as_str);
                if subtype == Some("task_started")
                    && frame.get("task_type").and_then(Value::as_str) == Some("local_agent")
                {
                    let task_id = frame
                        .get("task_id")
                        .and_then(Value::as_str)
                        .context("Claude local agent started without a task ID")?;
                    let run = frame.get("run_id").and_then(Value::as_str);
                    // A resumed task keeps its ID with a new, later-sorting run ID. Late or
                    // run-less starts must not replace a known newer run.
                    let known = self.active_agents.get(task_id).cloned().flatten();
                    if known.is_none() || run.is_some_and(|run| Some(run) >= known.as_deref()) {
                        self.active_agents
                            .insert(task_id.to_owned(), run.map(str::to_owned));
                    }
                }
                if subtype == Some("task_notification")
                    && matches!(
                        frame.get("status").and_then(Value::as_str),
                        Some("stopped" | "completed" | "failed" | "killed")
                    )
                    && let Some(task_id) = frame.get("task_id").and_then(Value::as_str)
                    && let Some(known) = self.active_agents.get(task_id)
                {
                    // A run-less or older-run terminal cannot prove that a known newer run stopped.
                    let run = frame.get("run_id").and_then(Value::as_str);
                    if known.is_none() || run.is_some_and(|run| Some(run) >= known.as_deref()) {
                        self.active_agents.remove(task_id);
                    }
                }
                if subtype == Some("session_state_changed") {
                    // Native idle already accounts for blocking tasks. The task snapshot also
                    // includes background shells, which must not veto this completion boundary.
                    idle = frame.get("state").and_then(Value::as_str) == Some("idle");
                }
            }
            if pending_failure.is_some()
                && (tool_work
                    || matches!(
                        frame.get("type").and_then(Value::as_str),
                        Some("assistant" | "stream_event" | "result")
                    ))
            {
                bail!(
                    "Claude emitted new activity after its provider failure; explicit recovery is required"
                );
            }
            let is_result = frame.get("type").and_then(Value::as_str) == Some("result");
            let is_idle = frame.get("type").and_then(Value::as_str) == Some("system")
                && frame.get("subtype").and_then(Value::as_str) == Some("session_state_changed")
                && frame.get("state").and_then(Value::as_str) == Some("idle");
            if matches!(
                frame.get("type").and_then(Value::as_str),
                Some("assistant" | "stream_event")
            ) && frame.get("parent_tool_use_id").is_none_or(Value::is_null)
            {
                pending_result = None;
                idle = false;
                if frame.get("type").and_then(Value::as_str) == Some("assistant") {
                    authentication_error = frame.get("error").and_then(Value::as_str)
                        == Some("authentication_failed")
                        && frame.get("user_message_uuid").and_then(Value::as_str)
                            == Some(user_message_uuid);
                    self.last_assistant_uuid =
                        frame.get("uuid").and_then(Value::as_str).map(str::to_owned);
                }
            }
            // Only a result is needed after delivery. Move stream and image frames into the channel.
            let result = is_result.then(|| frame.clone());
            if !(self.step_effort_enabled && frame["type"] == "control_response") {
                let send = events.send(frame);
                if let Some(deadline) = deadline {
                    tokio::time::timeout_at(deadline, send)
                        .await
                        .context("Claude bounded cleanup event delivery timed out")?
                        .context("Claude event consumer closed")?;
                } else {
                    send.await.context("Claude event consumer closed")?;
                }
            }
            if let Some(frame) = result {
                let abort_reason = execution_abort_reason(&frame);
                let result_commands = result_user_uuids(&frame)?;
                for id in &result_commands {
                    if queued_steering.remove(*id) {
                        self.queued_input_count
                            .fetch_sub(/*val*/ 1, std::sync::atomic::Ordering::SeqCst);
                    }
                }
                let matched_input = result_commands
                    .iter()
                    .any(|id| submitted_commands.contains(*id));
                if context_stop_deadline.is_some() && interrupt_id.is_none() && matched_input {
                    anyhow::ensure!(
                        frame["terminal_reason"] == "hook_stopped",
                        "Claude did not confirm stopping at the tool-batch hook"
                    );
                    stopped_for_context_reset = true;
                }
                let interrupted_execution = interrupt_id.is_some()
                    && matches!(abort_reason, Some("aborted_streaming" | "aborted_tools"))
                    && (result_commands
                        .iter()
                        .any(|id| commands.contains(*id) || cancelled_commands.contains(*id))
                        || (user_message_uuid.is_empty() && result_commands.is_empty()));
                if interrupted_execution {
                    interrupted_commands.extend(
                        result_commands
                            .iter()
                            .filter(|id| submitted_commands.contains(**id))
                            .map(|&id| id.to_owned()),
                    );
                }
                // Native reports provider failures as an error result with the `success` subtype.
                // A usage limit can end a turn after tool work; authentication fails before any.
                let failure = if interrupt_id.is_some()
                    || frame.get("is_error").and_then(Value::as_bool) != Some(true)
                    || frame.get("subtype").and_then(Value::as_str) != Some("success")
                {
                    None
                } else if authentication_error
                    && !tool_work_observed
                    && steering_order.is_empty()
                    && result_commands.contains(&user_message_uuid)
                {
                    Some(ExternalTurnFailure::Authentication)
                } else if frame.get("api_error").and_then(Value::as_str)
                    == Some("usage_limit_reached")
                    && matched_input
                {
                    Some(ExternalTurnFailure::UsageLimit)
                } else {
                    None
                };
                if !interrupted_execution
                    && failure.is_none()
                    && (frame.get("is_error").and_then(Value::as_bool) != Some(false)
                        || frame.get("subtype").and_then(Value::as_str) != Some("success"))
                {
                    if self.context_rollover_enabled
                        && matched_input
                        && frame["api_error"] == "prompt_too_long"
                    {
                        self.failure_result = Some(frame);
                        bail!(
                            "Claude's context limit was exceeded. SEN did not summarize or retry the prompt. Start a fresh chat and send a smaller input."
                        );
                    }
                    // Only known categories enter the user error. Arbitrary provider prose can
                    // contain prompts or credentials and remains in opt-in private diagnostics.
                    let category = match frame.get("subtype").and_then(Value::as_str) {
                        Some("success") => "provider/API error",
                        Some("error_max_turns") => "maximum turns exceeded",
                        Some("error_max_budget_usd") => "budget exceeded",
                        Some("error_during_execution") => "execution error",
                        Some("error_max_structured_output_retries") => "structured output failed",
                        Some(_) | None => "unknown result category",
                    };
                    self.failure_result = Some(frame);
                    bail!("Claude returned an unsuccessful turn result: {category}");
                }
                if failure.is_some() {
                    self.failure_result = Some(frame.clone());
                    pending_failure = failure;
                    failure_deadline = Some(Instant::now() + STOP_TIMEOUT);
                    idle = false;
                }
                // A notification turn can run while SEN is between turns, for example after
                // an interrupt leaves a background shell live. Accept one only after this turn's
                // own input succeeded, so a stale notification never answers new input.
                let notification = frame.pointer("/origin/kind").and_then(Value::as_str)
                    == Some("task-notification");
                let legacy_foreground_result = !user_message_uuid.is_empty()
                    && steering_order.is_empty()
                    && !notification
                    && context_stop_deadline.is_none()
                    && result_commands.is_empty();
                if !interrupted_execution {
                    latest_command_succeeded |= result_commands.contains(&latest_command.as_str());
                    for id in &result_commands {
                        commands.remove(*id);
                    }
                    if legacy_foreground_result {
                        commands.remove(user_message_uuid);
                    }
                }
                if user_message_uuid.is_empty()
                    || (!interrupted_execution
                        && (legacy_foreground_result
                            || matched_input
                            || (result_commands.is_empty()
                                && notification
                                && latest_command_succeeded
                                && commands.is_empty())))
                {
                    pending_result = Some(frame);
                }
            }
            // A result ends one generation, not necessarily the native agent's run.
            // Require explicit idle before the next SEN turn can consume this stream.
            if interrupt_id.is_some() {
                if is_idle && !self.active_agents.is_empty() {
                    bail!("Claude became idle before interrupted local agents stopped");
                }
                if interrupt_acknowledged
                    && withdrawals.is_empty()
                    && idle
                    && commands.is_empty()
                    && self.active_agents.is_empty()
                    && interrupted_commands.is_subset(&cancelled_commands)
                {
                    // Only an explicitly withdrawn, unconsumed suffix can stay
                    // pending in SEN. Never rewind across a delivered command.
                    let delivered = steering_order.len() - withdrawn.len();
                    anyhow::ensure!(
                        withdrawn.is_subset(&cancelled_commands)
                            && withdrawn.is_subset(&queued_steering)
                            && steering_order[delivered..]
                                .iter()
                                .all(|id| withdrawn.contains(id)),
                        "Claude did not reconcile withdrawn steering input"
                    );
                    return Ok(ExternalTurnOutcome {
                        result: pending_result,
                        interrupted: true,
                        stopped_for_context_reset: false,
                        submitted_steering_count: delivered,
                        failure: None,
                    });
                }
            }
        }
    }

    fn can_change_step_effort(&self) -> bool {
        self.step_effort_enabled
            && !self.transcript_uncertain
            && !self.background_work
            && self.active_agents.is_empty()
            && self.per_turn_effort_active == Some(true)
            && *self.mid_turn_delivery.borrow()
    }

    pub(super) fn observe_session_frame(&mut self, frame: &Value) -> Result<()> {
        if !frame.is_object() || frame.get("type").and_then(Value::as_str).is_none() {
            bail!("Claude emitted a JSON frame without an event type");
        }
        if let Some(id) = frame.get("session_id").and_then(Value::as_str)
            && id != self.session_id
        {
            self.process.warnings.push(json!({
                "type": "sen_warning",
                "session_id": id,
                "message": "Claude continued in a different session than the saved one. Earlier context may be missing.",
            }));
            self.session_id = id.to_owned();
        }
        if is_session_writes_lost(frame)
            && let Some(lost) = frame["lost"].as_array()
        {
            if lost.iter().any(|kind| kind == "transcript")
                && frame["transcript_session_ids"]
                    .as_array()
                    .is_some_and(|ids| {
                        ids.iter()
                            .any(|id| id.as_str() == Some(self.session_id.as_str()))
                    })
                && !self.transcript_uncertain
            {
                self.transcript_uncertain = true;
                tracing::warn!(
                    "Claude could not save this session's full transcript; it is unsafe to resume"
                );
            }
            if lost.iter().any(|kind| kind == "global_config") {
                tracing::warn!("Claude could not save changes to its global configuration");
            }
        }
        if frame["type"] == "system"
            && matches!(
                frame["subtype"].as_str(),
                Some("init" | "per_turn_effort_changed")
            )
            && let Some(active) = frame["per_turn_effort_active"].as_bool()
        {
            self.per_turn_effort_active = Some(active);
        }
        if frame.get("type").and_then(Value::as_str) == Some("system")
            && frame.get("subtype").and_then(Value::as_str) == Some("init")
        {
            if !self.initialized
                && !frame["tools"].as_array().is_some_and(|tools| {
                    !tools.is_empty()
                        && tools.iter().all(|tool| {
                            tool.as_str()
                                .is_some_and(|name| name.starts_with("mcp__tools__"))
                        })
                })
            {
                self.process.warnings.push(json!({
                    "type": "sen_warning",
                    "message": "Claude did not report only SEN tools. Other tools run outside SEN approvals, sandbox and policies.",
                }));
            }
            self.initialized = true;
            self.process
                .record_cli_version(&frame["claude_code_version"]);
            // Send now is never requested. This capability only identifies the verified
            // CLI generation whose UUID command lifecycle lets queued input be reconciled.
            self.mid_turn_delivery.send_replace(
                frame
                    .get("capabilities")
                    .and_then(Value::as_array)
                    .is_some_and(|items| {
                        items
                            .iter()
                            .any(|item| item.as_str() == Some("interrupt_send_now_v1"))
                    }),
            );
        }
        if frame["type"] == "system" && frame["subtype"] == "background_tasks_changed" {
            self.background_work = frame
                .get("tasks")
                .and_then(Value::as_array)
                .context("Claude reported background tasks without a task list")?
                .iter()
                .any(|task| task.get("ambient").and_then(Value::as_bool) != Some(true));
        }
        Ok(())
    }

    pub(super) fn idle_frame(&self, frame: &Value) -> IdleFrame {
        if frame["type"] == "system"
            && frame["subtype"] == "background_tasks_changed"
            && frame["tasks"]
                .as_array()
                .is_some_and(|tasks| tasks.iter().any(|task| task["ambient"] != true))
        {
            IdleFrame::BackgroundStart
        } else if frame["type"] == "command_lifecycle"
            || (self.step_effort_enabled && frame["type"] == "control_response")
            || (frame["type"] == "system"
                && (matches!(
                    frame["subtype"].as_str(),
                    Some("init" | "per_turn_effort_changed" | "background_tasks_changed")
                ) || (frame["subtype"] == "session_state_changed" && frame["state"] == "idle")))
        {
            IdleFrame::Metadata
        } else {
            IdleFrame::Activity
        }
    }

    #[tracing::instrument(skip_all)]
    pub(super) async fn shutdown(
        &mut self,
        mode: ClaudeShutdown,
        publish: impl Fn(&Self),
    ) -> Result<()> {
        self.usable = false;
        self.process.close_stdin();
        let retiring = matches!(mode, ClaudeShutdown::Retire);
        // The CLI reports lost writes on stdout after the final result, immediately before exit.
        // Read concurrently with shutdown so a full frame channel cannot prevent its exit.
        let drain = timeout(STOP_TIMEOUT, async {
            let mut late_activity = false;
            while let Some(frame) = self.process.frames.recv().await {
                match frame {
                    Ok(frame) if is_session_writes_lost(&frame) => {
                        self.observe_session_frame(&frame)?;
                        publish(self);
                    }
                    Ok(frame) if retiring => {
                        late_activity |= !matches!(self.idle_frame(&frame), IdleFrame::Metadata)
                            || (frame["type"] == "command_lifecycle"
                                && matches!(frame["state"].as_str(), Some("queued" | "started")));
                        self.observe_session_frame(&frame)?;
                    }
                    Ok(_) => {}
                    Err(error) if error.is::<frames::StdoutClosed>() => break,
                    Err(error) => return Err(error),
                }
            }
            let status = self.process.child.wait().await?;
            // After a reconciled auth or usage error, closing stdin yields status 1.
            // In this case Claude reports lost writes only on stderr; require a clean EOF.
            if !status.success() {
                anyhow::ensure!(
                    self.reconciled_failure
                        && status.code() == Some(1)
                        && self.process.wait_for_stderr().await
                        && self.process.stderr_is_empty(),
                    "Claude exited without confirming transcript persistence: {status}"
                );
            }
            if retiring {
                // stdin is closed, so keep the old linkage recovery-required rather than
                // claiming an unprojected frame was included in the replacement window.
                anyhow::ensure!(!late_activity, "Claude produced late activity during retirement; keeping the current window for recovery");
                anyhow::ensure!(!self.transcript_uncertain, "Claude could not confirm the saved transcript during retirement; keeping the current window for recovery");
            }
            Ok::<(), anyhow::Error>(())
        })
        .await
        .context("Claude did not finish its shutdown output before the deadline")
        .and_then(std::convert::identity);
        if drain.is_err() {
            self.transcript_uncertain = true;
            publish(self);
        }
        let cleanup = self.process.terminate().await;
        self.process.wait_for_stderr().await;
        drain.and(cleanup)
    }

    fn can_stop_for_context_reset(&self) -> bool {
        self.context_rollover_enabled && !self.transcript_uncertain && self.no_pending_work()
    }

    pub(super) fn can_retire_idle(&self) -> bool {
        self.usable && self.first_frame.is_none() && self.no_pending_work()
    }

    fn no_pending_work(&self) -> bool {
        !self.background_work
            && self.active_agents.is_empty()
            && self
                .queued_input_count
                .load(std::sync::atomic::Ordering::SeqCst)
                == 0
    }

    pub(super) fn tool_batch_hook_enabled(&self) -> bool {
        self.step_effort_enabled || self.context_rollover_enabled
    }
}

pub fn validate_prompt(prompt: &Prompt) -> Result<()> {
    // UUIDs emitted by the adapter always have this fixed width.
    let frame = user_frame(prompt, "00000000-0000-0000-0000-000000000000");
    let limit = frames::FramePolicy::ClaudeImages.input_limit(&frame);
    anyhow::ensure!(
        serde_json::to_vec(&frame)?.len() < limit,
        "Claude input exceeds the native stream-json frame limit ({limit} bytes); reduce the image or prompt size"
    );
    Ok(())
}

fn user_frame(prompt: &Prompt, uuid: &str) -> Value {
    let content = match prompt {
        Prompt::Text(text) => json!(text),
        Prompt::Blocks(blocks) => Value::Array(blocks.iter().map(|block| match block {
            InputBlock::Text { text } => json!({"type": "text", "text": text}),
            InputBlock::Image { mime_type, data } => json!({
                "type": "image", "source": {"type": "base64", "media_type": mime_type, "data": data}
            }),
        }).collect()),
    };
    json!({"type":"user", "uuid":uuid, "message":{"role":"user","content":content}})
}
