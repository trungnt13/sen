use std::collections::HashSet;
use std::sync::Arc;

use anyhow::Context;
use codex_async_utils::OrCancelExt;
use codex_external_runtime::ClaudeBatchDecision;
use codex_external_runtime::ClaudeRuntime;
use codex_external_runtime::ClaudeToolBatch;
use codex_features::Feature;
use codex_history::ContextTransitionActor;
use codex_history::ResponseItemEnvelope;
use codex_protocol::models::ResponseItem;
use codex_protocol::openai_models::NativeRuntime;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::WarningEvent;
use tokio_util::sync::CancellationToken;

use crate::context::ContextualUserFragment;
use crate::context::DeveloperInstructions;
use crate::context::TokenBudgetReminder;
use crate::context::world_state::AdditionalContextState;
use crate::context::world_state::WorldState;
use crate::session::SubmittedAdditionalContext;
use crate::session::TurnInput;
use crate::session::context_window::ResetRequest;
use crate::session::note_status;
use crate::session::note_status::SaveRequest;
use crate::session::session::Session;
use crate::session::step_context::StepContext;
use crate::session::turn;
use crate::session::turn_context::TurnContext;

pub(super) const NATIVE_EFFORTS: &[&str] = &["low", "medium", "high", "xhigh", "max"];

impl Session {
    pub(crate) fn render_native_additional_context(
        &self,
        section: AdditionalContextState,
        source: Option<[u8; 20]>,
    ) -> Vec<TurnInput> {
        let updates = {
            let mut baseline = self
                .external_runtime
                .additional_context_baseline
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let (snapshot, updates) = WorldState::render_section(
                section,
                baseline.rendered.as_ref().map(|state| &state.snapshot),
                std::iter::empty(),
            );
            baseline.rendered = Some(Arc::new(super::state::RenderedAdditionalContext {
                snapshot,
                source,
            }));
            updates
        };
        self.annotated_additional_context_updates(updates)
            .map(TurnInput::ResponseItem)
            .collect()
    }
}

pub(super) fn submitted_additional_context(
    session: &Session,
    turn: &TurnContext,
    context: &SubmittedAdditionalContext,
) -> Vec<TurnInput> {
    let section = AdditionalContextState::new(
        context.entries.iter(),
        session.enabled(Feature::UntrustedAsToolOutput),
        &turn.session_telemetry,
        &session.context_ids,
    );
    let source = matches!(
        NativeRuntime::for_model(&turn.model_info().slug),
        Some((NativeRuntime::Agy, _))
    )
    .then(|| super::state::context_fingerprint(context));
    session.render_native_additional_context(section, source)
}

pub(super) struct PreparedContext {
    pub(super) step: Arc<StepContext>,
    pub(super) injections: Vec<ResponseItem>,
    connectors: HashSet<String>,
}

impl PreparedContext {
    /// Record the loaded skills and plugins, without a World State update.
    #[tracing::instrument(level = "trace", skip_all)]
    pub(super) async fn record_injections(self, session: &Session) {
        let Self {
            step,
            injections,
            connectors,
        } = self;
        session.merge_connector_selection(connectors).await;
        if !injections.is_empty() {
            session
                .record_conversation_items(&step.turn, &step.settings.model_info, &injections)
                .await;
        }
    }
}

#[tracing::instrument(level = "trace", skip_all, err)]
pub(super) async fn capture(
    session: &Arc<Session>,
    turn: Arc<TurnContext>,
    input: &[TurnInput],
    restored_role: Option<&str>,
    cancellation: &CancellationToken,
) -> anyhow::Result<PreparedContext> {
    let user_input = turn::input_for_extensions(input);
    let (required_servers, mentioned_plugins) =
        turn::required_mcp_servers_for_input(session, &turn, &user_input)
            .or_cancel(cancellation)
            .await
            .map_err(|_| anyhow::anyhow!("SEN plugin preparation was cancelled"))?;
    let required_plugins = crate::plugins::collect_explicit_plugin_ids(&user_input);
    let step = session
        .capture_step_context_with_required_mcp_servers(
            turn,
            cancellation,
            &required_servers,
            &required_plugins,
        )
        .await?;
    // Native admission prepares injections before record() renders World State.
    // Reserve only the listing; explicit skill mentions still need the full catalog.
    step.extension_data
        .insert(codex_skills_extension::HostSkillsCatalogInWorldState);
    let (mut injections, connectors) = turn::build_skills_and_plugins(
        session,
        &step,
        &user_input,
        &mentioned_plugins,
        cancellation,
    )
    .await
    .context("SEN skill and plugin preparation was cancelled")?;
    if let Some(restored_role) = restored_role {
        injections.insert(
            /*index*/ 0,
            ContextualUserFragment::into(DeveloperInstructions::new(restored_role)),
        );
    }
    Ok(PreparedContext {
        step,
        injections,
        connectors,
    })
}

#[tracing::instrument(level = "trace", skip_all, err)]
pub(super) async fn record<F>(
    session: &Session,
    prepared: PreparedContext,
    refresh_project_instructions: bool,
    admit: impl FnOnce(&[ResponseItem], &[ResponseItem]) -> F + Send,
) -> anyhow::Result<()>
where
    F: std::future::Future<Output = anyhow::Result<()>> + Send,
{
    session
        .record_context_updates_after(
            &prepared.step,
            refresh_project_instructions,
            /*with_input*/ false,
            |items| admit(items, &prepared.injections),
        )
        .await?;
    prepared.record_injections(session).await;
    Ok(())
}

pub(super) fn publish_claude_compaction_instructions(process: &ClaudeRuntime, step: &StepContext) {
    // Preparation resolved the current snapshot even when no instructions apply.
    process.set_compaction_instructions(
        step.loaded_agents_md
            .as_ref()
            .and_then(|loaded| loaded.contextual_user_fragment().render().into_text())
            .unwrap_or_default(),
    );
}

/// A resumed Claude process can advertise step support only after its first input.
/// Keep the admitted task even if we cannot select effort at turn start.
pub(super) fn record_system1_inputs(session: &Session, turn: &TurnContext, input: &[TurnInput]) {
    for item in input {
        if matches!(
            item,
            TurnInput::UserInput { .. } | TurnInput::InterAgentCommunication(_)
        ) {
            session.record_system1_input(turn, item);
        }
    }
}

/// Claude pauses once for the whole tool batch. The SEN bridge has already
/// recorded the results, so use normal history, never the hook's duplicate payload.
#[tracing::instrument(skip_all)]
pub(super) async fn after_claude_tools(
    session: &Arc<Session>,
    step: &StepContext,
    checkpoint: &mut super::Checkpoint,
    reconfirm_effort: &mut bool,
    batch: ClaudeToolBatch,
    decision_eligible: bool,
    cancellation: &CancellationToken,
) {
    let turn = &step.turn;
    if batch.can_stop_for_context_reset
        && !cancellation.is_cancelled()
        && ((turn.reset_pending() && !session.reset_request_is_stale(turn).await)
            || (turn
                .extension_data
                .get::<super::events::RequestContext>()
                .is_some()
                && session
                    .services
                    .code_mode_service
                    .can_continue_native_cells(step)
                && session
                    .native_rollover_due(turn, Some(checkpoint), /*pending_tokens*/ 0)
                    .await
                && matches!(session.has_input_for_sampling(turn).await, Ok(false))))
    {
        // The driver can still decline if native activity raced this decision.
        let _ = batch.reply.send(ClaudeBatchDecision::StopForContextReset);
        return;
    }
    if !decision_eligible || !batch.can_change_effort {
        return;
    }
    turn.finish_system1_tool_batch(batch.tool_count);
    let selected = session
        .adapt_reasoning(
            turn,
            codex_config::System1Trigger::ToolResult,
            /*pending_input*/ &[],
            cancellation,
            Some(NATIVE_EFFORTS),
        )
        .await;
    let mode = session.system1_state(turn.config.system1.enabled, /*initial_revision*/ 0);
    let requested = if !mode.enabled || mode.error.is_some() {
        checkpoint.effort.clone()
    } else {
        selected.as_ref().map(ToString::to_string)
    };
    let change = requested.filter(|level| Some(level.as_str()) != checkpoint.native_effort());
    let decision = change.clone().map_or(
        ClaudeBatchDecision::Continue,
        ClaudeBatchDecision::ChangeEffort,
    );
    let sent = batch.reply.send(decision).is_ok();
    let sent = sent && batch.applied.await.is_ok();
    if let Some(level) = change
        && sent
    {
        if selected.is_some() {
            session.record_native_system1_effort_change();
        }
        checkpoint.adaptive_effort =
            Some(level).filter(|level| Some(level) != checkpoint.effort.as_ref());
    } else if !sent || cancellation.is_cancelled() {
        // Stop may have raced a native settings write. Let the owner finish
        // reconciling the interrupt, then confirm the next prompt's setting.
        *reconfirm_effort = true;
        return;
    }
    let applied = checkpoint
        .native_effort()
        .and_then(|level| level.parse().ok());
    if let Some(level) = &applied {
        session.record_applied_effort(step, level).await;
    }
    turn.fallback(mode.error.is_some() && checkpoint.adaptive_effort.is_none());
    session.sampled(step, applied.clone());
    session
        .report_system1_effort(turn, applied.clone(), /*eligible*/ true)
        .await;
    session.record_system1_model_step(turn, applied);
}

/// Retire the vendor conversation only at a drained and accounted native boundary.
/// Keep its ownership lock across the durable SEN rollover. A crash must never bind
/// a replacement history to the old provider session.
/// Returns whether the task needs another prompt.
#[tracing::instrument(skip_all)]
pub(super) async fn reset_if_requested(
    session: &Arc<Session>,
    step: &StepContext,
    lease: &mut super::RuntimeLease<'_>,
    input: &mut Vec<TurnInput>,
    cancellation: &CancellationToken,
) -> anyhow::Result<bool> {
    let turn = &step.turn;
    if !turn.reset_pending() {
        return Ok(false);
    }
    let _writes = session.exclude_note_writes().await;
    let actor = match session.take_new_context_window_request(turn).await {
        Some(ResetRequest::Run(actor)) => actor,
        Some(ResetRequest::Stale(message)) => {
            // The agent already ended its response, so it needs a prompt to continue.
            input.push(TurnInput::ResponseItem(ResponseItemEnvelope::new(
                ContextualUserFragment::into(message),
            )));
            return Ok(true);
        }
        None => return Ok(false),
    };
    // A Claude tool-batch stop was decided before response accounting.
    // Recheck the save after admitted writes settle, without preventing a
    // hard-limit reset or the fallback after unanswered save requests.
    if actor == ContextTransitionActor::Auto
        && session
            .native_budget_usage(
                turn,
                lease.runtime.as_ref().map(|runtime| &runtime.checkpoint),
            )
            .await
            .is_some_and(|(input, window)| note_status::fits_save(input, window))
        && session.awaiting_note(turn).await
    {
        input.push(TurnInput::ResponseItem(ResponseItemEnvelope::new(
            ContextualUserFragment::into(crate::context::DeveloperInstructions::new(
                "Context was not reset because the checkpoint changed. Save a current note before continuing.".to_string(),
            )),
        )));
        return Ok(true);
    }
    reset_window(session, step, lease, actor, cancellation).await
}

#[tracing::instrument(skip_all)]
async fn reset_window(
    session: &Arc<Session>,
    step: &StepContext,
    lease: &mut super::RuntimeLease<'_>,
    actor: ContextTransitionActor,
    cancellation: &CancellationToken,
) -> anyhow::Result<bool> {
    let turn = &step.turn;
    let runtime = lease.runtime.as_mut().context("missing native session")?;
    anyhow::ensure!(
        super::cursor::finalize(runtime, cancellation).await?,
        "Cursor did not confirm the previous turn was saved; keeping the current window"
    );
    anyhow::ensure!(
        runtime._lock.is_some() && matches!(runtime.linkage, super::Linkage::Saved),
        "Native context reset requires confirmed saved linkage to preserve the old window"
    );
    // Keep the owner in the lease until it accepts retirement. A refusal must
    // leave the pending continuation available to the next task.
    let mut runtime = match &mut runtime.runtime {
        super::RuntimeProcess::Claude(process) => {
            match process
                .retire_if_idle(!runtime.checkpoint.in_flight, cancellation)
                .await
            {
                Ok(true) => lease.runtime.take().context("missing native session")?,
                Ok(false) if cancellation.is_cancelled() => {
                    return Err(super::ConfirmedInterrupt.into());
                }
                Ok(false) if actor == ContextTransitionActor::Agent => {
                    return Err(super::NativePromptRejected(anyhow::anyhow!(
                        "Claude could not reset context: it is not at a confirmed idle boundary. The current window was kept."
                    )).into());
                }
                Ok(false) => {
                    session.send_event(turn, EventMsg::Warning(WarningEvent {
                        message: "Claude is not at a confirmed idle boundary; keeping the current window.".to_owned(),
                    })).await;
                    return Ok(false);
                }
                Err(error) => {
                    drop(lease.runtime.take());
                    return Err(error);
                }
            }
        }
        super::RuntimeProcess::Cursor(_) | super::RuntimeProcess::Agy(_) => {
            anyhow::ensure!(
                !cancellation.is_cancelled() && !runtime.checkpoint.in_flight,
                "Native context reset requires a completed turn"
            );
            let mut runtime = lease.runtime.take().context("missing native session")?;
            runtime.runtime.shutdown().await?;
            runtime
        }
    };
    runtime.bridge.shutdown().await?;
    if cancellation.is_cancelled() {
        return Err(super::ConfirmedInterrupt.into());
    }
    install_reset(
        session,
        step,
        &mut runtime.checkpoint,
        &runtime.checkpoint_path,
        actor,
    )
    .await?;
    Ok(true)
}

#[tracing::instrument(skip_all, err)]
async fn install_reset(
    session: &Arc<Session>,
    step: &StepContext,
    checkpoint: &mut super::Checkpoint,
    path: &std::path::Path,
    actor: ContextTransitionActor,
) -> anyhow::Result<()> {
    let history = session.shared_history_items().await;
    step.turn
        .extension_data
        .insert(UnreadNativeMail::capture(&history, checkpoint.mail_through));
    checkpoint.reset_from = Some(session.current_window().await.2);
    checkpoint.save(path)?;
    anyhow::ensure!(
        crate::compact_token_budget::run_context_reset(session, step, actor).await?,
        "Could not install fresh context"
    );
    *session
        .external_runtime
        .additional_context_baseline
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Default::default();
    step.turn.extension_data.insert(FreshWindow);
    Ok(())
}

// An oversized fixed prefix must not cause a reset loop within the same turn.
// Rearm after seeing a request below threshold in the new conversation.
pub(super) struct FreshWindow;

/// New callback mail cannot bypass a partially dispatched history batch.
pub(crate) struct MailBarrier;

pub(crate) struct UnreadNativeMail(
    pub(crate) std::collections::BTreeMap<usize, ResponseItemEnvelope>,
);

impl UnreadNativeMail {
    fn capture(history: &[ResponseItemEnvelope], through: u64) -> Self {
        Self(
            super::messages::unread_mail(history, through)
                .map(|(index, item)| (index, item.clone()))
                .collect(),
        )
    }
}

#[tracing::instrument(skip_all, err)]
pub(super) async fn before_prompt(
    session: &Arc<Session>,
    turn: &Arc<TurnContext>,
    lease: &mut super::RuntimeLease<'_>,
    pending_tokens: i64,
    cancellation: &CancellationToken,
) -> anyhow::Result<()> {
    let history = session.shared_history_items().await;
    if super::messages::unread_mail(&history, /*through*/ 0)
        .next()
        .is_some()
    {
        let through = if let Some(runtime) = &lease.runtime {
            runtime.checkpoint.mail_through
        } else if turn.config.ephemeral {
            0
        } else {
            let window = session.current_window().await.2;
            super::Checkpoint::read(&super::Checkpoint::path(session, turn))?
                .filter(|saved| !saved.is_retired(&window))
                .map_or(0, |saved| saved.mail_through)
        };
        let unread = UnreadNativeMail::capture(&history, through);
        if turn.extension_data.get::<UnreadNativeMail>().is_none()
            && let Some(task) = turn
                .extension_data
                .remove::<crate::session::context_window::TaskMail>()
        {
            // HTTP sampling receipts do not advance on native turns.
            let mut task = Arc::unwrap_or_clone(task);
            task.0 = unread
                .0
                .values()
                .filter_map(|item| item.metadata.as_ref()?.history_sequence)
                .filter(|seq| task.0.contains(seq))
                .collect();
            if !task.0.is_empty() {
                turn.extension_data.insert(task);
            }
        }
        // The ordinary input count excludes mail. Keep automatic rollover
        // blocked until the last deferred message joins a prompt.
        if !unread.0.is_empty() {
            turn.extension_data.insert(MailBarrier);
        }
        turn.extension_data.insert(unread);
    }
    drop(history);
    // Between prompts, do not invalidate results parked by a previous response.
    if session.services.code_mode_service.has_active_cells()
        && (session.external_runtime.rollover.load().is_none() || lease.runtime.is_none())
    {
        return Ok(());
    }
    let _writes = session.exclude_note_writes().await;
    // A cold Claude session can have a measured input count only in its checkpoint.
    let cold_claude = lease.runtime.is_none()
        && !turn.config.ephemeral
        && turn.config.features.enabled(Feature::TokenBudget)
        && matches!(
            NativeRuntime::for_model(&turn.model_info().slug),
            Some((NativeRuntime::ClaudeCode, _))
        );
    if !cold_claude
        && !session
            .native_rollover_due(
                turn,
                lease.runtime.as_ref().map(|runtime| &runtime.checkpoint),
                pending_tokens,
            )
            .await
    {
        return Ok(());
    }
    let count = session.native_input_after(usize::MAX).await?.0;
    let ready = |saved: &super::Checkpoint| {
        !saved.in_flight
            && saved.reset_from.is_none()
            && saved.model == turn.model_info().slug
            && saved.input_count == count
    };
    if let Some(runtime) = &lease.runtime {
        if !runtime.foreground_idle
            || runtime._lock.is_none()
            || !ready(&runtime.checkpoint)
            || matches!(&runtime.runtime, super::RuntimeProcess::Claude(process) if process.has_background_work() || process.has_unprojected_activity())
        {
            return Ok(());
        }
        let step = session
            .capture_speculative_step_context(Arc::clone(turn), cancellation)
            .await?;
        reset_window(
            session,
            &step,
            lease,
            ContextTransitionActor::Auto,
            cancellation,
        )
        .await?;
    } else {
        // Cold resume: retire the saved conversation without launching it first.
        // Aborting a warmup is not confirmation that its process and bridge stopped.
        if session
            .external_runtime
            .agy_prewarm
            .lock()
            .await
            .as_ref()
            .is_some_and(|task| !task.is_finished())
        {
            return Ok(());
        }
        let path = super::Checkpoint::path(session, turn);
        let ownership =
            if let Some((mut warm, lock)) = session.external_runtime.take_agy_prewarm().await {
                let stopped = warm.process.shutdown().await;
                let drained = warm.bridge.shutdown().await;
                stopped.and(drained)?;
                Some(lock)
            } else {
                super::Checkpoint::lock(&path)?
            };
        if let Some(_lock) = ownership
            && let Some(mut saved) = super::Checkpoint::read(&path)?.filter(ready)
            && !saved.is_retired(&session.current_window().await.2)
            && (!cold_claude
                || session
                    .native_rollover_due(turn, Some(&saved), pending_tokens)
                    .await)
        {
            if cancellation.is_cancelled() {
                return Err(super::ConfirmedInterrupt.into());
            }
            saved.validate_version()?;
            let step = session
                .capture_speculative_step_context(Arc::clone(turn), cancellation)
                .await?;
            install_reset(
                session,
                &step,
                &mut saved,
                &path,
                ContextTransitionActor::Auto,
            )
            .await?;
        }
    }
    Ok(())
}

/// The same reset point and setting as HTTP routes.
fn native_reset_limit(turn: &TurnContext, window: i64) -> i64 {
    let limit = window * 9 / 10;
    turn.config
        .model_auto_compact_token_limit
        .filter(|n| *n > 0)
        .map_or(limit, |n| n.min(limit))
}

/// Use the pinned Claude launch target for budget decisions before the
/// first result reports actual capacity. Do not expose it as verified headroom.
pub(super) struct ClaudeReminderWindow(pub(super) i64);

impl Session {
    #[tracing::instrument(skip_all)]
    async fn native_budget_usage(
        &self,
        turn: &TurnContext,
        checkpoint: Option<&super::Checkpoint>,
    ) -> Option<(i64, i64)> {
        let model = turn.model_info();
        let (runtime, _) = NativeRuntime::for_model(&model.slug)?;
        let verified = self.native_context_usage(turn, runtime, &model.slug).await;
        verified
            .or_else(|| {
                let window = turn.extension_data.get::<ClaudeReminderWindow>()?.0;
                let input = turn
                    .extension_data
                    .get::<super::events::RequestContext>()?
                    .usage
                    .input_tokens;
                (window > 0 && input > 0).then_some((input, window))
            })
            .or_else(|| {
                let saved = checkpoint.filter(|saved| saved.model == model.slug)?;
                Some((
                    saved.claude_rollover_input?,
                    saved.auto_compact_window.filter(|window| *window > 0)?,
                ))
            })
    }

    #[tracing::instrument(skip_all)]
    async fn native_rollover_due(
        &self,
        turn: &TurnContext,
        checkpoint: Option<&super::Checkpoint>,
        pending_tokens: i64,
    ) -> bool {
        let usage = self.native_budget_usage(turn, checkpoint).await;
        let Some((input, window)) = usage else {
            return false;
        };
        self.rollover_due_for_usage(turn, input, window, pending_tokens)
            .await
    }

    // Before accounting, the saved counters still describe the previous
    // request. Only the response that just ended can qualify its cells.
    #[tracing::instrument(skip_all)]
    pub(super) async fn queued_rollover_due(
        &self,
        step: &StepContext,
        runtime: NativeRuntime,
        result: Option<&serde_json::Value>,
        launch_window: Option<i64>,
    ) -> bool {
        let turn = &step.turn;
        if !matches!(self.has_input_for_sampling(turn).await, Ok(true)) {
            return false;
        }
        let usage = match runtime {
            NativeRuntime::Agy => result
                .and_then(super::completion::agy_last_request_usage)
                .map(|usage| usage.input_tokens)
                .zip(step.settings.model_info.resolved_context_window()),
            NativeRuntime::ClaudeCode if result.is_none() => {
                self.native_budget_usage(turn, /*checkpoint*/ None).await
            }
            NativeRuntime::ClaudeCode => result.and_then(|result| {
                let context = turn.extension_data.get::<super::events::RequestContext>()?;
                let window =
                    super::completion::claude_verified_window(&context, result, launch_window)
                        .or(launch_window)?;
                Some((context.usage.input_tokens, window))
            }),
            NativeRuntime::CursorAgent => None,
        };
        let Some((input, window)) = usage.filter(|(input, window)| *input > 0 && *window > 0)
        else {
            return false;
        };
        self.rollover_due_for_usage(turn, input, window, self.queued_input_tokens(turn).await)
            .await
    }

    #[tracing::instrument(skip_all)]
    async fn rollover_due_for_usage(
        &self,
        turn: &TurnContext,
        input: i64,
        window: i64,
        pending_tokens: i64,
    ) -> bool {
        if turn.config.ephemeral
            || !turn.config.features.enabled(Feature::TokenBudget)
            || !self.allows_auto_compaction()
            || turn.extension_data.get::<MailBarrier>().is_some()
        {
            return false;
        }
        if self.idle_reset_due(turn, input, pending_tokens).await {
            return true;
        }
        if input < native_reset_limit(turn, window) {
            turn.extension_data.remove::<FreshWindow>();
            return false;
        }
        turn.extension_data.get::<FreshWindow>().is_none()
            && !(note_status::fits_save(input.saturating_add(pending_tokens), window)
                && self.awaiting_note(turn).await)
    }

    #[tracing::instrument(skip_all)]
    pub(super) async fn native_reminder(&self, step: &StepContext) -> Option<TokenBudgetReminder> {
        if step.turn.config.ephemeral
            || step.token_budget.is_none()
            || !self.allows_auto_compaction()
            || step.turn.reset_pending()
        {
            return None;
        }
        let (input, window) = self
            .native_budget_usage(&step.turn, /*checkpoint*/ None)
            .await?;
        let limit = native_reset_limit(&step.turn, window);
        if input >= limit && step.turn.extension_data.get::<FreshWindow>().is_none() {
            if !note_status::fits_save(input, window) {
                step.turn.extension_data.remove::<note_status::SavingNote>();
                return None;
            }
            return match self
                .request_note(&step.turn, &step.settings.model_info)
                .await
            {
                SaveRequest::Ask(request) => Some(request),
                SaveRequest::Asked | SaveRequest::Proceed => None,
            };
        }
        crate::session::token_budget::claim_reminder(
            self,
            step,
            input,
            limit.saturating_sub(input).max(0),
            /*fallback_due*/ false,
        )
        .await
    }
}
