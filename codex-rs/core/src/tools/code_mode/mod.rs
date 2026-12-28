mod delegate;
mod execute_handler;
pub(crate) mod execute_spec;
mod output;
mod response_adapter;
mod telemetry;
mod terminal_wait;
mod tool_definitions;
mod wait_handler;
pub(crate) mod wait_spec;

use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::time::Duration;

use codex_code_mode::CellId;
use codex_code_mode::CodeModeNestedToolCall;
use codex_code_mode::CodeModeOutputTruncation;
use codex_code_mode::CodeModeSession;
use codex_code_mode::CodeModeSessionOptions;
use codex_code_mode::CodeModeSessionProvider;
use codex_code_mode::CodeModeToolKind;
use codex_code_mode::CodeModeToolResult;
use codex_code_mode::RuntimeResponse;
use codex_code_mode::SharedExecuteRequest;
use codex_features::Feature;
use codex_protocol::ThreadId;
use codex_protocol::items::MemoActivity;
use codex_protocol::items::MemoNote;
use codex_protocol::items::MemoReceipt;
use codex_protocol::models::FunctionCallOutputContentItem;
use codex_tool_call_id::ToolCallId;
use futures::future::join_all;
use serde_json::Value as JsonValue;
use tokio::sync::OnceCell;
use tokio_util::sync::CancellationToken;

use crate::config::CodeModeConfig;
use crate::function_tool::FunctionCallError;
use crate::original_image_detail::can_request_original_image_detail;
use crate::original_image_detail::sanitize_original_image_detail as sanitize_image_detail_items;
use crate::session::note_status::ReadNoteFirst;
use crate::session::note_status::SavingNote;
use crate::session::note_status::UnreadNote;
use crate::session::session::Session;
use crate::session::step_context::StepContext;
use crate::session::turn_context::TurnContext;
use crate::tools::ExecutedToolCalls;
use crate::tools::call_trace;
use crate::tools::context::FunctionToolOutput;
use crate::tools::context::SharedTurnDiffTracker;
use crate::tools::context::ToolPayload;
use crate::tools::parallel::ToolCallRuntime;
use crate::tools::router::ToolCall;
use crate::tools::router::ToolCallSource;
use codex_protocol::openai_models::ToolMode;
use codex_tools::ToolName;
use codex_utils_audio::estimate_tool_audio_tokens_without_cache;
use codex_utils_output_truncation::TruncationPolicy;
use codex_utils_output_truncation::formatted_truncate_function_output_items_with_policy;
use codex_utils_output_truncation::with_serialization_allowance;

use delegate::CodeModeCellDelegate;
use delegate::CodeModeDispatchBroker;
pub(crate) use delegate::CodeModeDispatchWorker;
use delegate::ParkedCellScope;
pub(crate) use execute_handler::CodeModeExecuteHandler;
use execute_handler::PreparedCodeModeCatalog;
pub(crate) use output::AgySteerReminder;
use output::CodeModeToolOutput;
use response_adapter::into_function_call_output_content_items;
pub(crate) use tool_definitions::code_mode_schema_options;
pub(crate) use tool_definitions::prepare_code_mode_tool_definitions;
pub(crate) use wait_handler::CodeModeWaitHandler;

pub(crate) const PUBLIC_TOOL_NAME: &str = codex_code_mode::PUBLIC_TOOL_NAME;
pub(crate) const WAIT_TOOL_NAME: &str = codex_code_mode::WAIT_TOOL_NAME;
const AGY_MAX_OBSERVATION_MS: u64 = (crate::external_runtime::AGY_MCP_TIMEOUT_SECONDS - 30) * 1_000;

/// Returns true for the code-mode `exec` tool in the default namespace.
pub(crate) fn is_exec_tool_name(tool_name: &ToolName) -> bool {
    tool_name.is_default_namespace() && tool_name.name == PUBLIC_TOOL_NAME
}

#[derive(Clone)]
pub(crate) struct ExecContext {
    pub(super) session: Arc<Session>,
    pub(super) turn: Arc<TurnContext>,
}

/// Recovery must not carry output across changes to additional tool grants.
fn has_additional_environment_grants(step: &StepContext) -> bool {
    step.environments.registrations().any(|environment| {
        step.turn
            .granted_permissions(&environment.selection().environment_id)
            .is_some()
    })
}

fn same_native_scope(original: &StepContext, current: &StepContext) -> bool {
    !has_additional_environment_grants(original)
        && !has_additional_environment_grants(current)
        && original.settings.model_info.slug == current.settings.model_info.slug
        && original.environments.all_selections() == current.environments.all_selections()
        && original
            .turn
            .permission_profile_for_environments(&original.environments)
            == current
                .turn
                .permission_profile_for_environments(&current.environments)
}

pub(crate) enum ParkedCellCleanup {
    StoppedBridge,
    AdditionalGrants,
    Abort,
}

pub(crate) struct CodeModeService {
    session: OnceCell<Arc<dyn CodeModeSession>>,
    prepared_catalog: Mutex<Option<PreparedCodeModeCatalog>>,
    session_provider: Arc<dyn CodeModeSessionProvider>,
    availability: Result<(), String>,
    dispatch_broker: Arc<CodeModeDispatchBroker>,
    default_exec_yield_time_ms: u64,
    heartbeat_interval_s: u32,
    shutdown_token: CancellationToken,
    unavailable_warning_emitted: AtomicBool,
    executed: AtomicBool,
}

impl CodeModeService {
    pub(crate) fn new(
        thread_id: ThreadId,
        session_provider: Arc<dyn CodeModeSessionProvider>,
        config: &CodeModeConfig,
        executed_tool_calls: ExecutedToolCalls,
    ) -> Self {
        let dispatch_broker = Arc::new(CodeModeDispatchBroker::new(thread_id, executed_tool_calls));
        let availability = session_provider.availability();
        Self {
            session: OnceCell::new(),
            prepared_catalog: Mutex::new(None),
            session_provider,
            availability,
            dispatch_broker,
            default_exec_yield_time_ms: config.default_exec_yield_time_ms,
            heartbeat_interval_s: config.heartbeat_interval_s,
            shutdown_token: CancellationToken::new(),
            unavailable_warning_emitted: AtomicBool::new(false),
            executed: AtomicBool::new(false),
        }
    }

    pub(crate) fn clear_prepared_catalog(&self) {
        self.prepared_catalog
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
    }

    /// Prewarming alone creates no state. An executed cell can leave store() values behind.
    pub(crate) fn has_executed(&self) -> bool {
        self.executed.load(Ordering::Relaxed)
    }

    pub(crate) fn is_available(&self) -> bool {
        self.availability.is_ok()
    }

    pub(crate) fn take_unavailable_warning(&self, tool_mode: ToolMode) -> Option<String> {
        let error = self.availability.as_ref().err()?;
        let behavior = match tool_mode {
            ToolMode::Direct => "Falling back to direct tools",
            ToolMode::CodeMode | ToolMode::CodeModeOnly => "Code mode will fail closed",
        };
        (!self
            .unavailable_warning_emitted
            .swap(true, Ordering::Relaxed))
        .then(|| {
            format!(
                "Code Mode is unavailable because {error}. {behavior}; enable `features.code_mode_host` and install `codex-code-mode-host`."
            )
        })
    }

    pub(crate) fn session_provider(&self) -> Arc<dyn CodeModeSessionProvider> {
        Arc::clone(&self.session_provider)
    }

    fn output_truncation(&self) -> CodeModeOutputTruncation {
        self.session
            .get()
            .map(|session| session.output_truncation())
            .unwrap_or_default()
    }

    async fn execute_shared(
        &self,
        mut request: SharedExecuteRequest,
        mut step_context: Arc<StepContext>,
    ) -> Result<codex_code_mode::StartedCell, String> {
        let yield_time_ms = request
            .yield_time_ms
            .unwrap_or(self.default_exec_yield_time_ms);
        request.yield_time_ms = Some(native_yield_time_ms(
            &step_context.settings.model_info,
            yield_time_ms,
        ));
        // Steering yields the outer observation, never the nested work. A cancelled
        // nested poll returns at once, so a script polling in a loop would spin.
        let preempt = step_context.preempt.clone();
        if preempt.is_some() {
            Arc::make_mut(&mut step_context).preempt = None;
        }
        let delegate = Arc::new(CodeModeCellDelegate {
            broker: Arc::clone(&self.dispatch_broker),
            step_context,
        });
        let session = self.session().await?;
        self.executed.store(true, Ordering::Relaxed);
        session.execute_shared(request, delegate, preempt).await
    }

    pub(crate) async fn wait(
        &self,
        request: codex_code_mode::WaitRequest,
        preempt: Option<CancellationToken>,
    ) -> Result<codex_code_mode::WaitOutcome, String> {
        self.session().await?.wait(request, preempt).await
    }

    pub(crate) async fn terminate(
        &self,
        request: codex_code_mode::TerminateRequest,
    ) -> Result<codex_code_mode::WaitOutcome, String> {
        self.session().await?.terminate(request).await
    }

    pub(crate) async fn interrupt_active_cells(&self) {
        if let Err(error) = self.drain_active_cells().await {
            tracing::warn!(%error, "failed to terminate interrupted code-mode cells");
        }
    }

    pub(crate) fn has_active_cells(&self) -> bool {
        !self.dispatch_broker.active_cell_ids().is_empty()
    }

    pub(crate) fn native_cell_ids(&self) -> Vec<String> {
        let mut ids = self
            .dispatch_broker
            .active_cell_ids()
            .into_iter()
            .filter(|id| self.dispatch_broker.parked_cell_scope(id).is_none())
            .map(|id| id.to_string())
            .collect::<Vec<_>>();
        ids.sort_unstable();
        ids
    }

    pub(crate) fn can_continue_native_cells(&self, step: &StepContext) -> bool {
        self.dispatch_broker.active_cell_ids().iter().all(|id| {
            // The retiring bridge discards its own parked completions on shutdown.
            self.dispatch_broker.parked_cell_scope(id).is_some()
                || self.dispatch_broker.yielded_cell(id).is_some_and(|cell| {
                    cell.step.turn.same_execution(&step.turn) && same_native_scope(&cell.step, step)
                })
        })
    }

    #[tracing::instrument(level = "trace", skip_all, err)]
    pub(crate) async fn drain_active_cells(&self) -> Result<(), String> {
        self.close_cells(/*retain*/ None).await.map(|_| ())
    }

    #[tracing::instrument(level = "trace", skip_all, err)]
    pub(crate) async fn discard_parked_cells(
        &self,
        reason: ParkedCellCleanup,
    ) -> Result<bool, String> {
        let Some(session) = self.session.get() else {
            return Ok(false);
        };
        let discarded = self
            .dispatch_broker
            .active_cell_ids()
            .into_iter()
            .filter(|cell_id| {
                self.dispatch_broker
                    .parked_cell_scope(cell_id)
                    .is_some_and(|scope| match reason {
                        ParkedCellCleanup::StoppedBridge => scope.bridge_stop.is_cancelled(),
                        ParkedCellCleanup::AdditionalGrants => {
                            has_additional_environment_grants(&scope.step)
                        }
                        ParkedCellCleanup::Abort => true,
                    })
            });
        let closed = join_all(discarded.map(|cell_id| async move {
            session.terminate(cell_id.clone().into()).await?;
            self.finish_cell_dispatch(&cell_id);
            Ok(())
        }))
        .await;
        let discarded = !closed.is_empty();
        closed.into_iter().collect::<Result<(), String>>()?;
        Ok(discarded)
    }

    #[tracing::instrument(level = "trace", skip_all, err)]
    pub(crate) async fn finish_native_cells(
        &self,
        bridge_stop: CancellationToken,
        window: String,
    ) -> Result<Option<String>, String> {
        self.close_cells(Some((bridge_stop, window))).await
    }

    #[tracing::instrument(level = "trace", skip_all, err)]
    async fn close_cells(
        &self,
        retain: Option<(CancellationToken, String)>,
    ) -> Result<Option<String>, String> {
        let Some(session) = self.session.get() else {
            return Ok(None);
        };
        const MAX_RETAINED_CELLS: usize = 8;
        // Inspect only a bounded candidate batch; stopping a live candidate can
        // use a slot without retaining a result. Stop all cells concurrently.
        let mut slots = MAX_RETAINED_CELLS;
        let mut ids = self.dispatch_broker.tracked_cell_ids();
        ids.sort_unstable_by(|a, b| a.as_str().cmp(b.as_str()));
        let mut pending = 0;
        let mut terminals = BTreeSet::new();
        let outcomes =
            join_all(ids.into_iter().map(|cell_id| {
                let yielded = retain.as_ref().and_then(|_| {
                    if self.dispatch_broker.parked_cell_scope(&cell_id).is_some()
                        || self.dispatch_broker.revoked(&cell_id)
                    {
                        return None;
                    }
                    self.dispatch_broker.yielded_cell(&cell_id)
                });
                let scope =
                    yielded.and_then(|cell| {
                        pending += 1;
                        let waits = cell
                            .waits
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        terminals.extend(waits.collectors.iter().filter_map(|(done, process)| {
                            process.filter(|_| !done.is_cancelled())
                        }));
                        if slots == 0 || has_additional_environment_grants(&cell.step) {
                            return None;
                        }
                        let (bridge_stop, window) = retain.as_ref()?;
                        if !self
                            .cell_originating_call(&cell_id)
                            .is_some_and(|origin| origin.window_id == *window)
                        {
                            return None;
                        }
                        slots -= 1;
                        Some(Arc::new(ParkedCellScope {
                            step: Arc::clone(&cell.step),
                            bridge_stop: bridge_stop.clone(),
                        }))
                    });
                async move {
                    match scope {
                        Some(scope) => {
                            if session.stop_if_running(cell_id.clone()).await? {
                                if self.dispatch_broker.park_cell(&cell_id, scope) {
                                    return Ok::<_, String>(Some(cell_id));
                                }
                                session.terminate(cell_id.clone().into()).await?;
                            }
                        }
                        None => {
                            session.terminate(cell_id.clone().into()).await?;
                        }
                    }
                    self.finish_cell_dispatch(&cell_id);
                    Ok(None)
                }
            }));
        let retained = outcomes
            .await
            .into_iter()
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .flatten()
            .map(|id| id.to_string())
            .collect::<Vec<_>>();
        if pending == 0 {
            return Ok(None);
        }
        let mut message = format!(
            "The native response ended with {pending} uncollected Code Mode cell(s). No script will be resumed automatically."
        );
        if !retained.is_empty() {
            message.push_str(&format!(" Buffered completions available through wait while this native session and its context remain unchanged: {}.", retained.join(", ")));
        }
        if pending > retained.len() {
            message.push_str(&format!(
                " No result could be retained for {} cell(s). Any unobserved partial output from stopped scripts was discarded.",
                pending - retained.len()
            ));
        }
        if !terminals.is_empty() {
            message.push_str(&format!(" Known terminal session IDs (current status unverified): {terminals:?}. Check them before rerunning commands."));
        }
        Ok(Some(message))
    }

    pub(crate) async fn shutdown(&self) -> Result<(), String> {
        self.shutdown_token.cancel();
        // Join any initialization already in progress without initializing an unused service.
        match self
            .session
            .get_or_try_init(|| async {
                Err::<Arc<dyn CodeModeSession>, String>(
                    "code mode session is shutting down".to_string(),
                )
            })
            .await
        {
            Ok(session) => session.shutdown().await,
            Err(_) => Ok(()),
        }
    }

    pub(crate) fn cell_originating_call(
        &self,
        cell_id: &codex_code_mode::CellId,
    ) -> Option<crate::tools::context::ToolCallOrigin> {
        self.dispatch_broker.cell_originating_call(cell_id)
    }

    pub(crate) fn finish_cell_dispatch(&self, cell_id: &CellId) {
        self.dispatch_broker.close_cell(cell_id);
    }

    pub(crate) fn start_turn_worker(
        &self,
        session: &Arc<Session>,
        step_context: Arc<StepContext>,
        tracker: SharedTurnDiffTracker,
    ) -> Option<CodeModeDispatchWorker> {
        if !step_context.tool_router.requires_code_mode_worker() {
            return None;
        }

        Some(
            self.dispatch_broker
                .start_turn_worker(Arc::clone(session), step_context, tracker),
        )
    }

    pub(crate) async fn session(&self) -> Result<Arc<dyn CodeModeSession>, String> {
        if self.shutdown_token.is_cancelled() {
            return Err("code mode session is shutting down".to_string());
        }
        self.session
            .get_or_try_init(|| async {
                if self.shutdown_token.is_cancelled() {
                    return Err("code mode session is shutting down".to_string());
                }
                let session = tokio::select! {
                    biased;
                    _ = self.shutdown_token.cancelled() => {
                        return Err("code mode session is shutting down".to_string());
                    }
                    session = async {
                        if self.heartbeat_interval_s == 0 {
                            self.session_provider.create_session().await
                        } else {
                            self.session_provider.create_session_with_options(CodeModeSessionOptions {
                                heartbeat_interval_s: self.heartbeat_interval_s,
                                ..self.session_provider.default_session_options()
                            }).await
                        }
                    } => session?,
                };
                if self.shutdown_token.is_cancelled() {
                    let _ = session.shutdown().await;
                    return Err("code mode session is shutting down".to_string());
                }
                Ok(session)
            })
            .await
            .map(Arc::clone)
    }
}

pub(super) fn default_output_tokens(
    turn: &TurnContext,
    model: &codex_protocol::openai_models::CatalogModel,
) -> usize {
    if let Some(limit) = turn.config.tool_output_token_limit {
        return limit;
    }
    if model.origin == codex_protocol::openai_models::ModelOrigin::Synthetic {
        return codex_code_mode::DEFAULT_MAX_OUTPUT_TOKENS_PER_EXEC_CALL;
    }
    TruncationPolicy::from(model.truncation_policy)
        .token_budget()
        .saturating_mul(2)
}

fn handle_runtime_response(
    model_info: &codex_protocol::openai_models::ModelInfo,
    response: RuntimeResponse,
    max_output_tokens: usize,
    output_truncation: CodeModeOutputTruncation,
    wall_time: Duration,
    turn: &TurnContext,
    reminder: Option<String>,
) -> CodeModeToolOutput {
    if matches!(response, RuntimeResponse::Terminated { .. }) {
        turn.reset_system1_stability();
    } else if matches!(&response, RuntimeResponse::Yielded { content_items, .. } if content_items.is_empty())
    {
        turn.record_system1_quiet_wait(&ToolCallSource::Direct);
    }
    let script_status = format_script_status(&response);
    let supports_original = can_request_original_image_detail(model_info);
    let host_duration = response
        .code_mode_host_duration()
        .filter(|_| turn.config.code_mode.experimental_show_cell_overhead);

    let (content_items, error_text) = match response {
        RuntimeResponse::Yielded { content_items, .. }
        | RuntimeResponse::Terminated { content_items, .. } => (content_items, None),
        RuntimeResponse::Result {
            content_items,
            error_text,
            ..
        } => (content_items, error_text),
    };
    let mut content_items = into_function_call_output_content_items(content_items);
    sanitize_image_detail_items(supports_original, &mut content_items);
    let success = error_text.is_none();
    if output_truncation == CodeModeOutputTruncation::Client {
        if let Some(error_text) = error_text {
            content_items.push(FunctionCallOutputContentItem::InputText {
                text: format!("Script error:\n{error_text}"),
            });
        }
        content_items = truncate_code_mode_result(content_items, max_output_tokens);
    }
    let mut output = FunctionToolOutput::from_content(content_items, Some(success));
    // Keep the observation intact in both live and replayed history. An explicit
    // tool_output_token_limit still takes precedence over the cell budget.
    let mut policy = TruncationPolicy::from(model_info.truncation_policy);
    let extend_history =
        turn.config.tool_output_token_limit.is_none() && max_output_tokens > policy.token_budget();
    if extend_history {
        policy = TruncationPolicy::Tokens(max_output_tokens);
    }
    // Preserve the producer's text preview and its notices. Keep the existing
    // history path for mixed media and overrides above the configured limit.
    let bounded_text = max_output_tokens <= policy.token_budget()
        && output
            .body
            .iter()
            .all(|item| matches!(item, FunctionCallOutputContentItem::InputText { .. }));
    if bounded_text || extend_history {
        output.history_limit =
            std::num::NonZeroUsize::new(with_serialization_allowance(policy).token_budget());
    }
    if let Some(text) = reminder {
        if bounded_text {
            output
                .body
                .push(FunctionCallOutputContentItem::InputText { text });
        } else {
            output.append_wait_reminder(text, policy);
        }
    }
    CodeModeToolOutput::new(output, script_status, wall_time, host_duration)
}

// Leave 30 seconds for bridge admission and result delivery.
fn native_yield_time_ms(model: &codex_protocol::openai_models::ModelInfo, requested: u64) -> u64 {
    if is_agy(model) {
        requested.min(AGY_MAX_OBSERVATION_MS)
    } else {
        requested
    }
}

/// The signal that interrupts nested Desktop thread waits, once per observation.
fn thread_wait_preempt(step: &StepContext) -> Option<&CancellationToken> {
    step.preempt
        .as_ref()
        .filter(|_| !crate::external_runtime::is_native_model(&step.settings.model_info.slug))
}

fn is_agy(model: &codex_protocol::openai_models::ModelInfo) -> bool {
    use codex_protocol::openai_models::NativeRuntime;
    matches!(
        NativeRuntime::for_model(&model.slug),
        Some((NativeRuntime::Agy, _))
    )
}

fn format_script_status(response: &RuntimeResponse) -> String {
    match response {
        RuntimeResponse::Yielded { cell_id, .. } => {
            format!("Script running with cell ID {cell_id}")
        }
        RuntimeResponse::Terminated { .. } => "Script terminated".to_string(),
        RuntimeResponse::Result { error_text, .. } => {
            if error_text.is_none() {
                "Script completed".to_string()
            } else {
                "Script failed".to_string()
            }
        }
    }
}

fn truncate_code_mode_result(
    items: Vec<FunctionCallOutputContentItem>,
    max_output_tokens: usize,
) -> Vec<FunctionCallOutputContentItem> {
    let policy = TruncationPolicy::Tokens(max_output_tokens);
    formatted_truncate_function_output_items_with_policy(
        items,
        policy,
        estimate_tool_audio_tokens_without_cache,
    )
}

// Submit synchronously so the recorder sees the call before the cell's dispatch gate closes.
fn submit_nested_tool(
    session: Arc<Session>,
    step_context: Arc<StepContext>,
    tool_runtime: ToolCallRuntime,
    invocation: CodeModeNestedToolCall,
    call_id: ToolCallId,
    cancellation_token: CancellationToken,
) -> Result<
    impl std::future::Future<Output = Result<CodeModeToolResult, FunctionCallError>> + Send + 'static,
    FunctionCallError,
> {
    let dispatch_started = std::time::Instant::now();
    let thread_id = session.thread_id;
    let CodeModeNestedToolCall {
        cell_id,
        runtime_tool_call_id,
        tool_name,
        tool_kind,
        input,
    } = invocation;
    let turn_id = step_context.turn.sub_id.clone();
    let tool_name = tool_name.with_default_namespace();
    // A cell can outlive a turn; the broker records arrival before a dispatching turn is known.
    tracing::event!(
        name: "codex.code_mode.nested_tool_dispatched",
        target: "codex_otel.trace_safe",
        tracing::Level::INFO,
        event.name = "codex.code_mode.nested_tool_dispatched",
        tool_name = tool_name.name.as_str(),
        tool_namespace = call_trace::namespace(&tool_name),
        tool_source = "code_mode",
        conversation.id = %thread_id,
        turn_id = turn_id.as_str(),
        cell.id = telemetry::trace_id(cell_id.as_str()),
        runtime_tool_call_id = telemetry::trace_id(&runtime_tool_call_id),
        call_id = call_id.as_str(),
    );
    let payload = if is_exec_tool_name(&tool_name) {
        Err(format!("{PUBLIC_TOOL_NAME} cannot invoke itself"))
    } else {
        build_nested_tool_payload(tool_kind, &tool_name, input)
    };
    let payload = match payload {
        Ok(payload) => payload,
        Err(error) => {
            call_trace::result_ready(
                thread_id,
                &turn_id,
                &tool_name,
                &call_id,
                call_trace::Source::CodeMode,
                dispatch_started.elapsed(),
            );
            step_context.turn.reset_system1_stability();
            return Err(FunctionCallError::RespondToModel(error));
        }
    };

    let call = ToolCall {
        tool_name,
        call_id,
        payload,
        encrypted_function_args: None,
        native_call: None,
    };
    let dedup_mcp_result = step_context
        .turn
        .config
        .features
        .enabled(Feature::CodeModeMcpResultDedup);
    let is_write_stdin =
        call.tool_name.is_default_namespace() && call.tool_name.name == "write_stdin";
    let is_memento = matches!(call.tool_name.namespace.as_deref(), Some("memo" | "recall"));
    let turn = Arc::clone(&step_context.turn);
    let result = tool_runtime.handle_tool_call_with_source(
        step_context,
        call,
        ToolCallSource::CodeMode {
            cell_id: cell_id.to_string(),
            runtime_tool_call_id,
        },
        cancellation_token,
        Arc::default(),
    );
    Ok(async move {
        let waits = session
            .services
            .code_mode_service
            .cell_waits(cell_id.to_string());
        if let Some(waits) = &waits {
            let mut waits = waits
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            waits.pending_nested_calls += 1;
            waits.ran_memento |= is_memento;
            waits.ran_other_tool |= !is_memento;
        }
        let output = result.await;
        let mut waits = waits.as_ref().map(|waits| {
            waits
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        });
        if let Some(waits) = waits.as_mut() {
            waits.pending_nested_calls -= 1;
        }
        let output = output?;
        let aborted = output.result.was_aborted();
        let receipt = output.result.memo_record();
        let result_id = receipt.is_some().then(|| output.call_id.to_string());
        let result = output.code_mode_result();
        if receipt.is_some_and(|receipt| receipt.activity == MemoActivity::NoteRead) {
            if turn.extension_data.get::<SavingNote>().is_some() {
                turn.extension_data.insert(ReadNoteFirst);
            }
            turn.extension_data.remove::<UnreadNote>();
        }
        if !aborted && let Some(mut waits) = waits {
            if let Some((record, call_id)) = receipt.zip(result_id) {
                let note = match &result {
                    CodeModeToolResult::Json(value) => {
                        value["path"].as_str().map(|path| MemoNote {
                            path: path.into(),
                            start_line: value["start_line"].as_u64(),
                            stop_line: value["stop_line"].as_u64(),
                            total_lines: value["total_lines"].as_u64(),
                            next_offset_chars: value["next_offset_chars"].as_u64(),
                        })
                    }
                    _ => None,
                };
                waits.last_memo_save = record.saves_note().then(|| call_id.clone());
                waits.memo_receipts.push(MemoReceipt {
                    call_id,
                    record,
                    note,
                });
            } else {
                waits.last_memo_save = None;
            }
        }
        match result {
            // A surviving cell must not treat the abort message as a successful write.
            CodeModeToolResult::Json(JsonValue::String(message)) if is_write_stdin && aborted => {
                Err(FunctionCallError::RespondToModel(message))
            }
            CodeModeToolResult::McpCallToolResult(value) if !dedup_mcp_result => {
                Ok(CodeModeToolResult::Json(value))
            }
            result => Ok(result),
        }
    })
}

fn build_nested_tool_payload(
    tool_kind: CodeModeToolKind,
    tool_name: &ToolName,
    input: Option<JsonValue>,
) -> Result<ToolPayload, String> {
    match tool_kind {
        CodeModeToolKind::Function => build_function_tool_payload(tool_name, input),
        CodeModeToolKind::Freeform => build_freeform_tool_payload(tool_name, input),
    }
}

fn build_function_tool_payload(
    tool_name: &ToolName,
    input: Option<JsonValue>,
) -> Result<ToolPayload, String> {
    let arguments = serialize_function_tool_arguments(tool_name, input)?;
    Ok(ToolPayload::Function { arguments })
}

fn serialize_function_tool_arguments(
    tool_name: &ToolName,
    input: Option<JsonValue>,
) -> Result<String, String> {
    match input {
        None => Ok("{}".to_string()),
        Some(JsonValue::Object(map)) => serde_json::to_string(&JsonValue::Object(map))
            .map_err(|err| format!("failed to serialize tool `{tool_name}` arguments: {err}")),
        Some(_) => Err(format!(
            "tool `{tool_name}` expects a JSON object for arguments"
        )),
    }
}

fn build_freeform_tool_payload(
    tool_name: &ToolName,
    input: Option<JsonValue>,
) -> Result<ToolPayload, String> {
    match input {
        Some(JsonValue::String(input)) => Ok(ToolPayload::Custom { input }),
        _ => Err(format!("tool `{tool_name}` expects a string input")),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::Arc;

    use super::build_nested_tool_payload;
    use super::truncate_code_mode_result;
    use crate::session::step_context::StepContext;
    use crate::session::tests::make_session_and_context;
    use crate::tools::context::ToolPayload;
    use crate::tools::registry::ToolRegistry;
    use crate::tools::router::ToolRouter;
    use crate::turn_diff_tracker::TurnDiffTracker;
    use codex_code_mode::CodeModeToolKind;
    use codex_protocol::models::FunctionCallOutputContentItem;
    use codex_protocol::openai_models::ToolMode;
    use codex_tools::ToolName;
    use serde_json::json;

    #[tokio::test]
    async fn turn_worker_uses_step_router_mode_instead_of_admitted_turn() {
        let (session, mut turn) = make_session_and_context().await;
        for feature in [
            codex_features::Feature::CodeModeOnly,
            codex_features::Feature::CodeMode,
        ] {
            Arc::make_mut(&mut turn.config)
                .features
                .disable(feature)
                .unwrap();
        }
        assert_eq!(
            crate::tools::effective_tool_mode(&turn, turn.model_info()),
            ToolMode::Direct
        );
        let session = Arc::new(session);
        let step_context = StepContext::for_test(Arc::new(turn));
        let router = Arc::new(ToolRouter::from_parts(
            ToolRegistry::empty_for_test(),
            Vec::new(),
            ToolMode::CodeModeOnly,
            BTreeMap::new(),
            /*exec_definitions*/ None,
            /*tool_namespaces_info*/ None,
            &[],
        ));
        let step_context = step_context.with_tool_router_for_test(router);
        let tracker = Arc::new(tokio::sync::Mutex::new(TurnDiffTracker::new()));

        let worker =
            session
                .services
                .code_mode_service
                .start_turn_worker(&session, step_context, tracker);

        assert!(worker.is_some());
    }

    #[test]
    fn build_nested_tool_payload_uses_function_kind() {
        let payload = build_nested_tool_payload(
            CodeModeToolKind::Function,
            &ToolName::plain("example"),
            Some(json!({ "value": 1 })),
        )
        .expect("function payload should serialize");

        match payload {
            ToolPayload::Function { arguments } => {
                assert_eq!(arguments, r#"{"value":1}"#.to_string());
            }
            other => panic!("expected function payload, got {other:?}"),
        }
    }

    #[test]
    fn build_nested_tool_payload_uses_freeform_kind() {
        let payload = build_nested_tool_payload(
            CodeModeToolKind::Freeform,
            &ToolName::plain("example"),
            Some(json!("hello")),
        )
        .expect("freeform payload should preserve string input");

        match payload {
            ToolPayload::Custom { input } => {
                assert_eq!(input, "hello".to_string());
            }
            other => panic!("expected freeform payload, got {other:?}"),
        }
    }

    #[test]
    fn truncated_text_output_starts_with_warning() {
        let items = vec![FunctionCallOutputContentItem::InputText {
            text: "0123456789012345678901234567890123456789".to_string(),
        }];

        assert_eq!(
            truncate_code_mode_result(items, /*max_output_tokens*/ 5),
            vec![FunctionCallOutputContentItem::InputText {
                text: concat!(
                    "Warning: truncated output (original token count: 10)\n",
                    "Total output lines: 1\n\n",
                    "0123456789…5 tokens truncated…0123456789"
                )
                .to_string(),
            }]
        );
    }

    #[test]
    fn over_budget_audio_output_is_omitted() {
        let items = vec![FunctionCallOutputContentItem::inline_audio(format!(
            "data:audio/wav;base64,{}",
            "A".repeat(100)
        ))];

        assert_eq!(
            truncate_code_mode_result(items, /*max_output_tokens*/ 5),
            vec![FunctionCallOutputContentItem::InputText {
                text: "[omitted 1 audio items ...]".to_string(),
            }]
        );
    }
}
