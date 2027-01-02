use super::Session;
use super::TurnContext;
use super::bridge::ExternalMessageBridge;
use super::cursor_resume;
use super::events::RequestContext;
use super::native_runtime_directory;
use crate::context::world_state::WorldStateSnapshot;
use crate::session::SubmittedAdditionalContext;
use anyhow::Context;
use codex_external_runtime::AgyRuntime;
use codex_external_runtime::ClaudeRuntime;
use codex_external_runtime::CursorRuntime;
use codex_features::Feature;
use codex_protocol::openai_models::NativeRuntime;
use codex_protocol::protocol::TokenUsage;
use serde::Deserialize;
use serde::Serialize;
use sha1::Digest;
use sha1::Sha1;
use std::collections::BTreeMap;
use std::fs::File;
use std::io::Write;
use std::path::Path;
use std::path::PathBuf;

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Checkpoint {
    pub(super) format_version: u8,
    /// Never reopen the retired process if SEN committed a new Memento window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) reset_from: Option<codex_protocol::ContextWindowId>,
    /// Keep linkage usable if a provider handoff fails before installing its window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) retired_in: Option<codex_protocol::ContextWindowId>,
    pub(super) model: String,
    /// Configured effort, kept separate from the native selection across resume.
    pub(super) effort: Option<String>,
    /// Fixed when a Claude or Cursor chat starts; later config edits must not break resume.
    pub(super) auto_compact_window: Option<i64>,
    pub(super) cwd: PathBuf,
    pub(super) session_id: String,
    pub(super) in_flight: bool,
    pub(super) input_count: usize,
    /// Deferred mail is dispatched independently of the ordinary prompt cursor.
    #[serde(default)]
    pub(super) mail_through: u64,
    /// Final native message of the last successful turn.
    pub(super) fork_point: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) cursor_checkpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) agy_usage: Option<[i64; 4]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) claude_usage: Option<BTreeMap<String, ModelUsage>>,
    /// Measured input without verified capacity. Only rollover may use the pinned window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) claude_rollover_input: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) adaptive_effort: Option<String>,
}

impl Checkpoint {
    pub(super) fn native_effort(&self) -> Option<&str> {
        self.adaptive_effort.as_deref().or(self.effort.as_deref())
    }

    pub(super) fn retained_effort(&self, model: &str, baseline: &Option<String>) -> Option<String> {
        if self.model == model && &self.effort == baseline {
            self.adaptive_effort.clone()
        } else {
            None
        }
    }

    pub(super) fn path(session: &Session, turn: &TurnContext) -> PathBuf {
        native_runtime_directory(turn.config.codex_home.as_path())
            .join(format!("{}.json", session.thread_id()))
    }

    /// Returns `None` when another SEN process is using the native session.
    pub(super) fn lock(path: &Path) -> anyhow::Result<Option<File>> {
        std::fs::create_dir_all(path.parent().context("missing native runtime directory")?)?;
        let lock = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(path.with_extension("lock"))?;
        match lock.try_lock() {
            Ok(()) => Ok(Some(lock)),
            Err(std::fs::TryLockError::WouldBlock) => Ok(None),
            Err(std::fs::TryLockError::Error(error)) => Err(error.into()),
        }
    }

    pub(super) fn read(path: &Path) -> anyhow::Result<Option<Self>> {
        match std::fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map(Some)
                .context("incompatible native session linkage; start a new chat"),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    pub(super) fn is_retired(&self, current: &codex_protocol::ContextWindowId) -> bool {
        self.retired_in
            .as_ref()
            .is_some_and(|window| window != current)
    }

    pub(super) fn format_version_for(runtime: NativeRuntime) -> u8 {
        match runtime {
            NativeRuntime::Agy => 7,
            NativeRuntime::ClaudeCode | NativeRuntime::CursorAgent => 3,
        }
    }

    pub(super) fn validate_version(&self) -> anyhow::Result<()> {
        let runtime = NativeRuntime::for_model(&self.model)
            .map(|(runtime, _)| runtime)
            .ok_or_else(|| anyhow::anyhow!("unknown native session model"))?;
        anyhow::ensure!(
            self.format_version == Self::format_version_for(runtime),
            "incompatible native session linkage; start a new chat"
        );
        Ok(())
    }

    pub(super) fn validate_model(&self, model: &str) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.model == model,
            "this chat was started with {}, not {model}; start a new chat to change models",
            self.model
        );
        Ok(())
    }

    pub(super) fn save(&self, path: &std::path::Path) -> anyhow::Result<()> {
        let temporary = path.with_extension(format!("{}.tmp", uuid::Uuid::new_v4()));
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temporary)?;
        file.write_all(&serde_json::to_vec(self)?)?;
        file.sync_all()?;
        std::fs::rename(&temporary, path)?;
        if let Some(parent) = path.parent() {
            File::open(parent)?.sync_all()?;
        }
        Ok(())
    }
}

/// The official CLI process serving one loaded native session.
pub(super) enum RuntimeProcess {
    Claude(ClaudeRuntime),
    Cursor(Box<CursorRuntime>),
    Agy(AgyRuntime),
}

impl RuntimeProcess {
    pub(super) async fn shutdown(&mut self) -> anyhow::Result<()> {
        match self {
            Self::Claude(runtime) => runtime.shutdown().await,
            Self::Cursor(runtime) => runtime.shutdown().await,
            Self::Agy(runtime) => runtime.shutdown().await,
        }
    }

    pub(super) fn diagnostic_snapshot(&self) -> serde_json::Value {
        match self {
            Self::Claude(runtime) => runtime.diagnostic_snapshot(),
            Self::Cursor(runtime) => runtime.diagnostic_snapshot(),
            Self::Agy(_) => serde_json::Value::Null,
        }
    }
}

/// Where a loaded session keeps its native linkage.
pub(super) enum Linkage {
    Saved,
    /// Ephemeral native threads do not save native linkage.
    Temporary,
}

pub(crate) struct ExternalSession {
    pub(super) initial_context: Option<serde_json::Value>,
    pub(super) runtime: RuntimeProcess,
    pub(super) foreground_idle: bool,
    pub(super) reconfirm_effort: bool,
    pub(super) cursor_input_confirmed: bool,
    pub(super) page_context: codex_config::PageContextPolicy,
    pub(super) bridge: ExternalMessageBridge,
    pub(super) checkpoint: Checkpoint,
    pub(super) checkpoint_path: PathBuf,
    pub(super) linkage: Linkage,
    pub(super) _lock: Option<File>,
    pub(super) diagnostic_capture: bool,
    pub(super) verify_resumed_usage: bool,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
pub(super) struct ModelUsage {
    billing: [i64; 4],
    thinking: Option<i64>,
}

fn claude_native_model(model: &str) -> String {
    if model.starts_with("sonnet-") || model.starts_with("opus-") {
        format!("claude-{model}")
    } else {
        model.to_owned()
    }
}

/// SEN model ID for a model that Claude reported.
pub(super) fn claude_model_id(selected: &str, reported: &str) -> String {
    let reported = reported.strip_suffix("[1m]").unwrap_or(reported);
    let native = claude_selected_model(selected);
    let suffix = native.and_then(|native| reported.strip_prefix(native.as_str()));
    let same = suffix.is_some_and(|date| {
        date.is_empty()
            || date
                .strip_prefix('-')
                .is_some_and(|date| date.len() == 8 && date.bytes().all(|b| b.is_ascii_digit()))
    });
    // Claude labels its own error messages "<synthetic>".
    if same || !reported.starts_with("claude-") {
        selected.to_owned()
    } else {
        format!("{}/{reported}", NativeRuntime::ClaudeCode.id())
    }
}

/// Exact native model selected in SEN. Aliases such as "opus" do not name one.
pub(super) fn claude_selected_model(selected: &str) -> Option<String> {
    let model = claude_native_model(NativeRuntime::for_model(selected)?.1);
    let model = model.strip_suffix("[1m]").unwrap_or(&model);
    model.starts_with("claude-").then(|| model.to_owned())
}

fn decode_model_usage(result: &serde_json::Value) -> Option<BTreeMap<String, ModelUsage>> {
    result["modelUsage"]
        .as_object()
        .filter(|models| !models.is_empty())
        .and_then(|models| {
            models
                .iter()
                .map(|(model, usage)| {
                    let mut counters = [0; 4];
                    for (index, field) in [
                        "inputTokens",
                        "cacheReadInputTokens",
                        "cacheCreationInputTokens",
                        "outputTokens",
                    ]
                    .into_iter()
                    .enumerate()
                    {
                        counters[index] = usage[field].as_i64().filter(|value| *value >= 0)?;
                    }
                    let thinking = match usage.get("thinkingTokens") {
                        Some(tokens) => Some(tokens.as_i64().filter(|tokens| *tokens >= 0)?),
                        None => None,
                    };
                    if thinking.is_some_and(|thinking| thinking > counters[3]) {
                        return None;
                    }
                    Some((
                        model.clone(),
                        ModelUsage {
                            billing: counters,
                            thinking,
                        },
                    ))
                })
                .collect::<Option<BTreeMap<_, _>>>()
        })
}

impl Linkage {
    pub(super) fn save(
        &self,
        checkpoint: &Checkpoint,
        path: &std::path::Path,
    ) -> anyhow::Result<()> {
        match self {
            Self::Saved => checkpoint.save(path),
            Self::Temporary => Ok(()),
        }
    }
}

pub(super) enum SessionStart {
    New { id: String },
    Resume { id: String },
}

impl ExternalSession {
    #[tracing::instrument(skip_all)]
    pub(super) async fn spawn_runtime(
        bridge: &ExternalMessageBridge,
        system_instructions: String,
        host: &Session,
        turn: &TurnContext,
        checkpoint: &Checkpoint,
        session: SessionStart,
        saved_checkpoint_path: Option<&Path>,
        owns_checkpoint: bool,
    ) -> anyhow::Result<RuntimeProcess> {
        let (runtime, model) =
            NativeRuntime::for_model(&checkpoint.model).context("not a native runtime model")?;
        anyhow::ensure!(
            runtime != NativeRuntime::Agy,
            "Antigravity requires a print bridge"
        );
        if runtime == NativeRuntime::CursorAgent {
            let store_directory = saved_checkpoint_path.map(cursor_resume::store_directory);
            let resume = match session {
                SessionStart::New { .. } => {
                    if let Some(directory) = &store_directory {
                        cursor_resume::create_directory(directory)?;
                    }
                    None
                }
                SessionStart::Resume { .. } => {
                    let directory = store_directory.as_deref().unwrap_or(bridge.directory());
                    cursor_resume::check_directory(directory)?;
                    Some(cursor_resume::reference(checkpoint)?)
                }
            };
            let runtime = CursorRuntime::spawn(codex_external_runtime::CursorOptions {
                model: model.to_owned(),
                effort: checkpoint.native_effort().map(str::to_owned),
                system_instructions,
                bridge_directory: bridge.directory().to_owned(),
                store_directory,
                resume,
            })
            .await?;
            return Ok(RuntimeProcess::Cursor(Box::new(runtime)));
        }
        let model = claude_native_model(model);
        let session = match session {
            SessionStart::New { id } if saved_checkpoint_path.is_some() => {
                codex_external_runtime::ClaudeSession::New { id }
            }
            SessionStart::New { id } => codex_external_runtime::ClaudeSession::NewTemporary { id },
            SessionStart::Resume { id } => codex_external_runtime::ClaudeSession::Resume { id },
        };
        let mut runtime = ClaudeRuntime::spawn(codex_external_runtime::ClaudeOptions {
            executable: PathBuf::from("claude"),
            cwd: checkpoint.cwd.clone(),
            model,
            effort: checkpoint.native_effort().map(str::to_owned),
            auto_compact_window: checkpoint.auto_compact_window,
            session_kind: if super::is_thread_spawn_child(turn) {
                codex_external_runtime::ClaudeSessionKind::Child
            } else {
                codex_external_runtime::ClaudeSessionKind::Chat
            },
            enable_step_effort: turn
                .config
                .system1
                .update_on
                .contains(&codex_config::System1Trigger::ToolResult)
                && host.native_system1_eligible(turn, super::context::NATIVE_EFFORTS),
            enable_context_rollover: saved_checkpoint_path.is_some()
                && owns_checkpoint
                && host.allows_auto_compaction()
                && turn.config.features.enabled(Feature::TokenBudget),
            system_prompt: system_instructions,
            session,
            bridge_directory: bridge.directory().to_owned(),
            queued_input_count: std::sync::Arc::clone(&host.external_runtime.queued_input_count),
        })
        .await?;
        if let Err(error) = bridge.wait_ready().await {
            if let Err(shutdown_error) = runtime.shutdown().await {
                tracing::warn!(%shutdown_error, "Claude startup cleanup also failed");
            }
            return Err(error);
        }
        Ok(RuntimeProcess::Claude(runtime))
    }

    /// Usage since the previous result for each native model that ran.
    pub(super) fn measure_usage_delta(
        &mut self,
        result: &serde_json::Value,
    ) -> Option<Vec<(String, TokenUsage)>> {
        let current = decode_model_usage(result);
        let previous = std::mem::replace(&mut self.checkpoint.claude_usage, current);
        // An empty pre-login session has no per-model counters. A zero baseline is
        // safe only if the independent turn report below confirms every field.
        let previous = previous.or_else(|| self.verify_resumed_usage.then(Default::default));
        let (Some(previous), Some(current)) = (previous, &self.checkpoint.claude_usage) else {
            return None;
        };
        if previous.keys().any(|model| !current.contains_key(model)) {
            return None;
        }
        let mut deltas = Vec::new();
        for (model, counters) in current {
            let baseline = previous.get(model).copied().unwrap_or(ModelUsage {
                billing: [0; 4],
                thinking: Some(0),
            });
            let billing = counter_delta(counters.billing, baseline.billing)?;
            let thinking = match (counters.thinking, baseline.thinking) {
                (Some(current), Some(previous)) => current
                    .checked_sub(previous)
                    .filter(|n| (0..=billing[3]).contains(n))?,
                // An inactive legacy model cannot add thinking without adding output.
                _ if billing[3] == 0 => 0,
                _ => return None,
            };
            let [uncached, cached, written, output] = billing;
            let usage = usage_from_counts([uncached, cached, written, output, thinking])?;
            deltas.push((model.clone(), usage));
        }
        Some(deltas)
    }
}

/// Native cumulative counters are usable only when every component is monotonic.
pub(super) fn counter_delta(mut current: [i64; 4], previous: [i64; 4]) -> Option<[i64; 4]> {
    for (count, old) in current.iter_mut().zip(previous) {
        *count = count.checked_sub(old).filter(|delta| *delta >= 0)?;
    }
    Some(current)
}

pub(super) fn usage_from_counts(
    [uncached, cached, written, output, thinking]: [i64; 5],
) -> Option<TokenUsage> {
    let input = uncached.checked_add(cached)?.checked_add(written)?;
    (0..=output).contains(&thinking).then_some(TokenUsage {
        input_tokens: input,
        cached_input_tokens: cached,
        cache_write_input_tokens: written,
        output_tokens: output,
        reasoning_output_tokens: thinking,
        total_tokens: input.checked_add(output)?,
        codex_rollout_budget_units: None,
    })
}

pub(crate) struct RuntimeSlot {
    // Owned by the runtime, never by the TurnContext held by the bridge.
    pub(super) rollover: arc_swap::ArcSwapOption<super::bridge::BridgeTurn>,
    // Native queued input is absorbed only after the current tool boundary.
    pub(crate) queued_input_count: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    pub(crate) authentication_required: std::sync::atomic::AtomicBool,
    // Native prompt admission and Page filtering happen after rendering this context.
    // Do not put this tentative baseline in the persisted Responses world state.
    pub(super) additional_context_baseline: std::sync::Mutex<AdditionalContextBaseline>,
    pub(super) agy_prewarm: tokio::sync::Mutex<Option<super::agy_prewarm::Prewarm>>,
    state: std::sync::Mutex<SlotState>,
    returned: tokio::sync::Notify,
    pub(crate) continuation_admission: tokio::sync::Semaphore,
    pub(super) continuation_listener: std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
    pub(crate) turn_finished: tokio::sync::Notify,
}

#[derive(Default)]
pub(super) struct AdditionalContextBaseline {
    pub(super) rendered: Option<std::sync::Arc<RenderedAdditionalContext>>,
    pub(super) submitted: Option<std::sync::Arc<RenderedAdditionalContext>>,
}

pub(super) struct RenderedAdditionalContext {
    pub(super) snapshot: WorldStateSnapshot,
    // A tool extension has no complete client map. In that case, require a prompt.
    pub(super) source: Option<[u8; 20]>,
}

pub(super) fn context_fingerprint(context: &SubmittedAdditionalContext) -> [u8; 20] {
    // The map is ordered. Stream directly into the digest, without copying client values.
    let mut digest = Sha1::new();
    serde_json::to_writer(&mut digest, &context.entries).expect("serializable client context");
    digest.finalize().into()
}

impl AdditionalContextBaseline {
    pub(super) fn matches(&self, context: &SubmittedAdditionalContext) -> bool {
        match &self.rendered {
            None => context.entries.is_empty(),
            Some(state) => state
                .source
                .as_ref()
                .is_some_and(|source| *source == context_fingerprint(context)),
        }
    }
}

impl Default for RuntimeSlot {
    fn default() -> Self {
        Self {
            queued_input_count: Default::default(),
            authentication_required: Default::default(),
            additional_context_baseline: Default::default(),
            agy_prewarm: Default::default(),
            rollover: Default::default(),
            state: Default::default(),
            returned: Default::default(),
            continuation_admission: tokio::sync::Semaphore::new(/*permits*/ 1),
            continuation_listener: Default::default(),
            turn_finished: Default::default(),
        }
    }
}

#[derive(Default)]
struct SlotState {
    runtime: Option<ExternalSession>,
    leased: bool,
    discard_on_return: bool,
}

// TokenCount has no model identity; never apply its capacity to a different model.
struct ReportedContextModel {
    configured: String,
    reported: String,
}

impl Session {
    #[tracing::instrument(skip_all)]
    pub(crate) async fn record_native_context_usage(
        &self,
        turn: &TurnContext,
        model: Option<&str>,
        usage: TokenUsage,
        window: Option<i64>,
    ) {
        self.set_reported_context_usage(usage, window).await;
        self.set_native_context_model(turn, model.filter(|_| window.is_some()));
    }

    pub(crate) fn set_native_context_model(&self, turn: &TurnContext, reported: Option<&str>) {
        let store = &self.services.thread_extension_data;
        if let Some(model) = reported {
            store.insert(ReportedContextModel {
                configured: turn.model_info().slug.clone(),
                reported: model.to_owned(),
            });
        } else {
            store.remove::<ReportedContextModel>();
        }
    }

    #[tracing::instrument(skip_all)]
    pub(crate) async fn native_context_tokens_remaining(
        &self,
        turn: &TurnContext,
        runtime: NativeRuntime,
        model: &str,
    ) -> Option<i64> {
        let (input, window) = self.native_context_usage(turn, runtime, model).await?;
        Some(window.saturating_sub(input).max(0))
    }

    #[tracing::instrument(skip_all)]
    pub(super) async fn native_context_usage(
        &self,
        turn: &TurnContext,
        runtime: NativeRuntime,
        model: &str,
    ) -> Option<(i64, i64)> {
        let reported = self
            .services
            .thread_extension_data
            .get::<ReportedContextModel>()?;
        if reported.configured != model {
            return None;
        }
        let snapshot = self.token_usage_info().await?;
        let window = snapshot.model_context_window?;
        let input = if runtime == NativeRuntime::ClaudeCode
            && let Some(live) = turn.extension_data.get::<RequestContext>()
        {
            // Only a completed result verifies the capacity of Claude's active model.
            if reported.reported != live.model {
                return None;
            }
            live.usage.input_tokens
        } else {
            snapshot.last_token_usage.input_tokens
        };
        (window > 0 && input > 0).then_some((input, window))
    }
}

impl RuntimeSlot {
    /// Reports a parent busy with a SEN-owned turn or live native background work.
    pub(crate) fn is_busy(&self) -> bool {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.leased
            || state.runtime.as_ref().is_some_and(|session| {
                session.checkpoint.in_flight
                    || match &session.runtime {
                        RuntimeProcess::Claude(runtime) => {
                            runtime.has_background_work() || runtime.has_unprojected_activity()
                        }
                        RuntimeProcess::Cursor(_) | RuntimeProcess::Agy(_) => false,
                    }
            })
    }

    pub(super) async fn take_for_shutdown(&self) -> anyhow::Result<Option<ExternalSession>> {
        let returned = async {
            loop {
                // Register before inspecting state so all concurrent shutdown waiters wake.
                let notification = self.returned.notified();
                tokio::pin!(notification);
                notification.as_mut().enable();
                let ready = {
                    let mut state = self
                        .state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if state.leased {
                        None
                    } else {
                        Some(state.runtime.take())
                    }
                };
                if let Some(runtime) = ready {
                    return runtime;
                }
                notification.await;
            }
        };
        match tokio::time::timeout(std::time::Duration::from_secs(/*secs*/ 5), returned).await {
            Ok(runtime) => Ok(runtime),
            Err(_) => {
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                state.discard_on_return = true;
                // A late return is killed by Drop rather than becoming an unowned idle process.
                drop(state.runtime.take());
                anyhow::bail!(
                    "native runtime did not return from its aborted turn within five seconds"
                )
            }
        }
    }
}

/// Returns the process on success, error, or forced destruction of its turn future.
pub(super) struct RuntimeLease<'a> {
    slot: &'a RuntimeSlot,
    pub(super) runtime: Option<ExternalSession>,
}

impl<'a> RuntimeLease<'a> {
    pub(super) fn take(slot: &'a RuntimeSlot) -> anyhow::Result<Self> {
        let mut state = slot
            .state
            .lock()
            .map_err(|_| anyhow::anyhow!("native session lock was poisoned"))?;
        anyhow::ensure!(!state.leased, "native runtime is already in use");
        state.leased = true;
        let runtime = state.runtime.take();
        Ok(Self { slot, runtime })
    }
}

impl Drop for RuntimeLease<'_> {
    fn drop(&mut self) {
        let mut state = self
            .slot
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let runtime = self.runtime.take();
        // A discarded process stops here, so the next lease can reopen the saved session.
        if !std::mem::take(&mut state.discard_on_return) {
            state.runtime = runtime;
        }
        state.leased = false;
        self.slot.returned.notify_waiters();
    }
}

impl Drop for RuntimeSlot {
    fn drop(&mut self) {
        if let Some(listener) = self
            .continuation_listener
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            listener.abort();
        }
    }
}
