use std::collections::HashSet;
use std::sync::Arc;

use anyhow::Context;
use codex_async_utils::OrCancelExt;
use codex_external_runtime::ClaudeToolBatch;
use codex_features::Feature;
use codex_protocol::models::ResponseItem;
use tokio_util::sync::CancellationToken;

use crate::context::ContextualUserFragment;
use crate::context::DeveloperInstructions;
use crate::context::TokenBudgetReminder;
use crate::context::world_state::AdditionalContextState;
use crate::context::world_state::WorldState;
use crate::session::SubmittedAdditionalContext;
use crate::session::TurnInput;
use crate::session::session::Session;
use crate::session::step_context::StepContext;
use crate::session::turn;
use crate::session::turn_context::TurnContext;

pub(super) const NATIVE_EFFORTS: &[&str] = &["low", "medium", "high", "xhigh", "max"];

impl Session {
    pub(crate) fn render_native_additional_context(
        &self,
        section: AdditionalContextState,
    ) -> Vec<TurnInput> {
        let updates = {
            let mut baseline = self
                .external_runtime
                .additional_context_baseline
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let (snapshot, updates) = WorldState::render_section(
                section,
                baseline.rendered.as_deref(),
                std::iter::empty(),
            );
            baseline.rendered = Some(Arc::new(snapshot));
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
    session.render_native_additional_context(section)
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
            .map_err(|_| anyhow::anyhow!("ASM plugin preparation was cancelled"))?;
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
    .context("ASM skill and plugin preparation was cancelled")?;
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
    cancellation: &CancellationToken,
) {
    let turn = &step.turn;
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
    if batch.reply.send(change.clone()).is_err() {
        return;
    }
    if let Some(level) = change
        && batch.applied.await.is_ok()
    {
        if selected.is_some() {
            session.record_native_system1_effort_change();
        }
        checkpoint.adaptive_effort =
            Some(level).filter(|level| Some(level) != checkpoint.effort.as_ref());
    } else if cancellation.is_cancelled() {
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
    session
        .report_system1_effort(turn, applied.clone(), /*eligible*/ true)
        .await;
    session.record_system1_model_step(turn, applied);
}

/// Retire the vendor conversation only at a drained and accounted native boundary.
/// Keep its ownership lock across the durable SEN rollover. A crash must never bind
/// a replacement history to the old provider session.
#[tracing::instrument(skip_all)]
pub(super) async fn reset_if_requested(
    session: &Arc<Session>,
    step: &StepContext,
    lease: &mut super::RuntimeLease<'_>,
    cancellation: &CancellationToken,
) -> anyhow::Result<bool> {
    let turn = &step.turn;
    if !session.take_new_context_window_request(turn).await {
        return Ok(false);
    }
    let runtime = lease.runtime.as_mut().context("missing native session")?;
    super::cursor::prepare_prompt(session, turn, runtime, /*replay*/ None, cancellation).await?;
    anyhow::ensure!(
        !cancellation.is_cancelled()
            && !runtime.checkpoint.in_flight
            && matches!(runtime.linkage, super::Linkage::Saved)
            && session
                .services
                .thread_extension_data
                .get::<crate::HistoryNotesAvailable>()
                .is_some(),
        "Native context reset requires a confirmed, recoverable session"
    );
    if let super::RuntimeProcess::Claude(process) = &runtime.runtime {
        anyhow::ensure!(
            !process.has_background_work() && !process.has_unprojected_activity(),
            "Claude still has pending work; keeping the current window"
        );
    }
    let window = session.current_window().await.2;
    let checkpoint = turn
        .extension_data
        .remove::<crate::session::context_window::MementoCheckpoint>()
        .filter(|checkpoint| checkpoint.window_id == window)
        .context("No confirmed Memento checkpoint; keeping the current window")?;
    let mut runtime = lease.runtime.take().expect("checked above");
    runtime.runtime.shutdown().await?;
    runtime.bridge.shutdown().await?;
    runtime.checkpoint.reset_from = Some(window);
    runtime.checkpoint.save(&runtime.checkpoint_path)?;
    anyhow::ensure!(
        crate::compact_token_budget::run_context_reset(session, step, Some(&checkpoint.path))
            .await?,
        "Could not install fresh context"
    );
    *session
        .external_runtime
        .additional_context_baseline
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Default::default();
    Ok(true)
}

/// The pinned Claude launch target is useful for advisory reminders before the
/// first result reports actual capacity. Do not expose it as verified headroom.
pub(super) struct ClaudeReminderWindow(pub(super) i64);

impl Session {
    #[tracing::instrument(skip_all)]
    pub(super) async fn native_reminder(&self, step: &StepContext) -> Option<TokenBudgetReminder> {
        let model = &step.settings.model_info;
        if !step.turn.supports_context_action(model)
            || !self.allows_auto_compaction()
            || step.turn.reset_pending()
            || !step.turn.config.features.enabled(Feature::TokenBudget)
        {
            return None;
        }
        let (runtime, _) = codex_protocol::openai_models::NativeRuntime::for_model(&model.slug)?;
        let verified = self
            .native_context_usage(&step.turn, runtime, &model.slug)
            .await;
        let (input, window) = verified.or_else(|| {
            let window = step.turn.extension_data.get::<ClaudeReminderWindow>()?.0;
            let input = step
                .turn
                .extension_data
                .get::<super::events::RequestContext>()?
                .usage
                .input_tokens;
            (window > 0 && input > 0).then_some((input, window))
        })?;
        crate::session::token_budget::claim_reminder(
            self,
            step,
            input,
            window.saturating_sub(input).max(0),
            /*fallback_due*/ false,
        )
        .await
    }
}
