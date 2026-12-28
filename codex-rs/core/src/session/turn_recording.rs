//! Records prompts and queued input in delivery order.
//! A failed write must not discard unrelated input from a drained batch.

use crate::context::world_state::AdditionalContextState;
use crate::context::world_state::ContextDelivery;
use crate::context::world_state::WorldState;
use crate::session::InputQueueEntry;
use crate::session::SubmittedAdditionalContext;
use crate::session::TurnInput;
use crate::session::TurnInputQueue;
use crate::session::session::Session;
use crate::session::turn_context::TurnContext;
use codex_protocol::error::CodexErr;
use codex_protocol::error::Result as CodexResult;
use codex_protocol::items::FunctionCallOutputItem;
use codex_protocol::items::FunctionCallOutputKind;
use codex_protocol::items::TurnItem;
use codex_protocol::models::FunctionCallOutputBody;
use codex_protocol::models::ResponseItem;
use codex_protocol::openai_models::InputModality;
use codex_protocol::openai_models::ModelInfo;
use codex_protocol::protocol::AdditionalContextKind;
use codex_protocol::protocol::TurnAbortReason;
use codex_thread_store::PersistContext;
use codex_user_input::ResolvedUserInput;
use std::borrow::Cow;
use std::sync::Arc;
use tracing::instrument;

#[derive(Debug, Default)]
pub(crate) struct RecordedInputs {
    pub(super) deferred_mail_sequence: Option<u64>,
    pub(super) native_mail_sequence: Option<u64>,
    pub(super) terminal_result_sequence: Option<u64>,
}

#[derive(Clone, Copy)]
pub(crate) enum Recording {
    Live(PersistContext),
    Interrupted,
}

impl TurnInputQueue {
    /// If the worker left its opening prompt, record it with the pending batch.
    /// Otherwise the finalizer still owns the queue, including any unread mail.
    pub(crate) async fn record_parked_input(
        &mut self,
        session: &Arc<Session>,
        context: &Arc<TurnContext>,
        abort_reason: Option<&TurnAbortReason>,
    ) -> CodexResult<()> {
        let input = context.take_initial_input();
        // Suspension resumes this turn, so persist late input even when the opener
        // was already recorded. Explicit aborts retain their own mail cleanup.
        if input.is_none() && (abort_reason.is_some() || self.is_empty()) {
            return Ok(());
        }
        record_input_entries(
            session,
            context,
            &context.capture_current_model_info(),
            input.as_deref(),
            &self.take(),
            if abort_reason == Some(&TurnAbortReason::Interrupted) {
                Recording::Interrupted
            } else {
                Recording::Live(PersistContext::Standard)
            },
        )
        .await?;
        Ok(())
    }

    /// Injection acknowledges queueing. After the task stops, save its mail
    /// before interruption or suspension discards the remaining input.
    pub(crate) async fn record_agent_mail(
        &mut self,
        session: &Arc<Session>,
        context: &TurnContext,
    ) {
        let model_info = context.capture_current_model_info();
        // Native deliveries can return to the mailbox after the turn ends.
        self.queued_steer = None;
        let local = self.items.extract_if(.., |entry| {
            !matches!(entry.input, TurnInput::InterAgentCommunication(_))
        });
        for entry in local {
            let TurnInput::ResponseItem(item) = entry.input else {
                continue;
            };
            if !matches!(item.item.as_ref(), ResponseItem::AgentMessage { .. }) {
                continue;
            }
            if let Some(additional_context) = entry.additional_context {
                record_delivered_additional_context(
                    session,
                    context,
                    &model_info,
                    &additional_context,
                    ContextDelivery::Replace,
                )
                .await;
            }
            session
                .record_annotated_conversation_items(context, &model_info, vec![item])
                .await;
        }
    }
}

#[instrument(name = "record_inputs", level = "trace", skip_all)]
pub(crate) async fn record_input_entries(
    sess: &Arc<Session>,
    turn_context: &Arc<TurnContext>,
    model_info: &ModelInfo,
    initial_input: Option<&[TurnInput]>,
    pending_input: &[InputQueueEntry],
    recording: Recording,
) -> CodexResult<RecordedInputs> {
    // Stop preserves explicit context without collecting more world state or audio metadata.
    let interrupted = matches!(recording, Recording::Interrupted);
    let persist_context = match recording {
        Recording::Live(context) => context,
        Recording::Interrupted => PersistContext::Standard,
    };
    if (!interrupted || matches!(initial_input, Some([])))
        && let Some(pending) = turn_context.extension_data.get::<PendingToolContext>()
    {
        let sections = std::mem::take(&mut *pending.lock().await);
        for section in sections {
            // Tool-produced updates are ordinary history, not active client IDs.
            let (_, updates) = WorldState::render_section(section, /*previous*/ None, []);
            let items = sess.annotated_additional_context_updates(updates).collect();
            sess.record_annotated_conversation_items(turn_context, model_info, items)
                .await;
        }
    }
    // A started turn owns one initial submission; consume its context exactly once.
    let initial_context = turn_context
        .extension_data
        .remove::<SubmittedAdditionalContext>();
    // A single sample can only look up the last delivered map. Render earlier
    // maps beside their requests, including when the final map is an explicit clear.
    let mut remaining_maps = pending_input
        .iter()
        .filter(|entry| entry.additional_context.is_some())
        .count()
        + usize::from(initial_input.is_some() && initial_context.is_some());
    let mut delivery = || {
        remaining_maps -= 1;
        if remaining_maps == 0 {
            ContextDelivery::Replace
        } else {
            ContextDelivery::Superseded
        }
    };
    // An empty original submission can deliver context by itself; missing input
    // means its original submission is no longer available for delivery.
    if matches!(initial_input, Some([]))
        && let Some(context) = initial_context.as_deref()
    {
        record_delivered_additional_context(sess, turn_context, model_info, context, delivery())
            .await;
        record_context_only_prompt(sess, turn_context, context).await;
    }
    let initial_input = initial_input.unwrap_or_default();
    // A forced interrupt can drop the drained batch while a checkpoint is waiting.
    // Record hosted follow-ups and their injected corrections before that wait.
    let batch_hosted_mail = persist_context == PersistContext::SteeredUserInput
        && turn_context.config.multi_agent_v2.disable_native_tools
        && pending_input.iter().any(|entry| matches!(
            &entry.input,
            TurnInput::ResponseItem(item) if matches!(item.item.as_ref(), ResponseItem::AgentMessage { .. })
        ));
    let mut checkpoint_agent_mail = false;
    let mut recorded = RecordedInputs::default();
    let mut input_error = None;
    for input_item in recordable_inputs(
        model_info,
        initial_input,
        pending_input,
        initial_context.as_deref(),
    ) {
        let (input_item, additional_context) = input_item?;
        if let Some(context) = additional_context {
            record_delivered_additional_context(
                sess,
                turn_context,
                model_info,
                context,
                delivery(),
            )
            .await;
        } else if !interrupted {
            sess.record_submission_context(turn_context, model_info, /*input*/ None)
                .await;
        }
        if batch_hosted_mail && let TurnInput::InterAgentCommunication(mail) = input_item.as_ref() {
            sess.record_inter_agent_communication(turn_context, model_info, mail.clone())
                .await;
            turn_context.reset_system1_stability();
            checkpoint_agent_mail = true;
            continue;
        }
        // Tool outputs retain their durability barrier, including in mixed input batches.
        let input_persist_context = if persist_context == PersistContext::SteeredUserInput
            && matches!(input_item.as_ref(), TurnInput::FunctionCallOutput { .. })
        {
            PersistContext::Standard
        } else {
            persist_context
        };
        // Owned inputs were stripped of unsupported audio and cannot lead to a model step.
        let decision_input = match (&input_item, recording) {
            (
                Cow::Borrowed(
                    item @ (TurnInput::UserInput { .. } | TurnInput::InterAgentCommunication(_)),
                ),
                Recording::Live(_),
            ) => Some(*item),
            _ => None,
        };
        let is_deferred_mail = persist_context == PersistContext::Standard
            && (turn_context.config.multi_agent_v2.disable_native_tools
                || crate::external_runtime::is_native_model(&model_info.slug))
            && matches!(
                input_item.as_ref(),
                TurnInput::ResponseItem(item) if item.metadata.is_none()
                    && super::inject::plaintext_agent_messages([item.item.as_ref()]).is_some()
            );
        match record_pending_input(
            sess,
            turn_context,
            model_info,
            input_item.into_owned(),
            input_persist_context,
        )
        .await
        {
            Ok(sequence) => {
                if is_deferred_mail {
                    recorded.deferred_mail_sequence = sequence;
                    if crate::external_runtime::is_native_model(&model_info.slug) {
                        recorded.native_mail_sequence = sequence;
                    }
                } else if let Some(TurnInput::InterAgentCommunication(mail)) = decision_input
                    && mail.deferred_native_mail
                    && let Some(sequence) = sequence
                {
                    recorded.native_mail_sequence = Some(sequence);
                    if mail.is_terminal_result() {
                        recorded.terminal_result_sequence = Some(sequence);
                    }
                }
                if let Some(item) = decision_input {
                    sess.record_system1_input(turn_context, item);
                }
            }
            Err(error) => {
                // The batch has left the queue. Persist its unrelated siblings before failing.
                input_error.get_or_insert(error);
            }
        }
    }
    if checkpoint_agent_mail {
        sess.ensure_rollout_materialized(persist_context).await;
    }
    // The batch has left the input queue. Persist every accepted item before the
    // optional lookup can suspend this task long enough for an interrupt to abort it.
    if !interrupted && (!initial_input.is_empty() || !pending_input.is_empty()) {
        super::file_audio::resolve_pending(sess).await;
    }
    if let Some(error) = input_error {
        sess.conversation.stop_for_history_recovery().await;
        return Err(CodexErr::Io(error));
    }
    Ok(recorded)
}

pub(crate) async fn record_pending_input(
    sess: &Arc<Session>,
    turn_context: &Arc<TurnContext>,
    model_info: &ModelInfo,
    pending_input: TurnInput,
    persist_context: PersistContext,
) -> std::io::Result<Option<u64>> {
    match pending_input {
        TurnInput::UserInput {
            content,
            client_id,
            metadata,
        } => {
            sess.record_user_prompt_and_emit_turn_item(
                turn_context.as_ref(),
                model_info,
                content.as_slice(),
                client_id,
                metadata,
                persist_context,
            )
            .await?;
        }
        // Raw steers can imitate any context wrapper and have no verified source.
        TurnInput::ResponseItem(mut item) => {
            if persist_context == PersistContext::Standard
                && crate::external_runtime::is_native_model(&model_info.slug)
            {
                super::inject::defer_injected_mail(&mut item);
            }
            return sess
                .record_input_item(turn_context, model_info, item, super::InputOrigin::UNKNOWN)
                .await
                .map(Some);
        }
        TurnInput::FunctionCallOutput {
            item,
            kind,
            is_steer,
            original,
        } => {
            sess.record_input_item(
                turn_context,
                model_info,
                item.clone(),
                super::InputOrigin::UNKNOWN,
            )
            .await?;
            if let ResponseItem::FunctionCallOutput {
                id: Some(id),
                name: Some(name),
                namespace,
                output,
                ..
            } = Arc::unwrap_or_clone(original.unwrap_or(item.item))
            {
                let item = TurnItem::FunctionCallOutput(FunctionCallOutputItem {
                    id: id.to_string(),
                    name,
                    namespace,
                    output: output.body,
                    kind,
                    is_steer,
                });
                sess.emit_turn_item_started(turn_context, &item).await;
                sess.emit_turn_item_completed(turn_context, item).await;
            }
            sess.ensure_rollout_materialized(persist_context).await;
        }
        TurnInput::InterAgentCommunication(communication) => {
            let must_save =
                communication.deferred_native_mail && communication.encrypted_content.is_none();
            let pending_terminal = must_save
                && persist_context == PersistContext::TurnStart
                && communication.is_terminal_result();
            let sequence = sess
                .record_inter_agent_communication(turn_context, model_info, communication)
                .await;
            sess.ensure_rollout_materialized(persist_context).await;
            if must_save && sequence.is_none() {
                return Err(std::io::Error::other(
                    "Failed to persist deferred native mail",
                ));
            }
            if pending_terminal && let Some(sequence) = sequence {
                let mut state = sess.state.lock().await;
                state.pending_terminal_result_sequence =
                    state.pending_terminal_result_sequence.max(sequence);
            }
            return Ok(sequence);
        }
    }
    Ok(None)
}

pub(crate) async fn record_delivered_additional_context(
    sess: &Session,
    turn_context: &TurnContext,
    model_info: &ModelInfo,
    context: &SubmittedAdditionalContext,
    delivery: ContextDelivery,
) {
    let previous = sess.active_client_context().await;
    let input = WorldState::input_state(
        sess.services.extensions.context_only_input_source(),
        turn_context,
        model_info,
        context.clone(),
        previous.as_ref(),
        &sess.context_ids,
        delivery,
    );
    sess.record_submission_context(turn_context, model_info, Some(input))
        .await;
}

/// Records the prompt for display only: world state may truncate or deduplicate it.
#[instrument(level = "trace", skip_all)]
pub(crate) async fn record_context_only_prompt(
    sess: &Session,
    turn_context: &TurnContext,
    context: &SubmittedAdditionalContext,
) {
    if let Some(source) = sess.services.extensions.context_only_input_source()
        && let Some(entry) = context.entries.get(source)
        && entry.kind == AdditionalContextKind::Untrusted
    {
        let item = TurnItem::FunctionCallOutput(FunctionCallOutputItem {
            id: sess.context_ids.next_turn_item_id().to_string(),
            name: source.to_owned(),
            namespace: Some("agent".to_owned()),
            output: FunctionCallOutputBody::Text(entry.value.clone()),
            kind: Some(FunctionCallOutputKind::Automation),
            is_steer: false,
        });
        sess.emit_turn_item_started(turn_context, &item).await;
        sess.emit_turn_item_completed(turn_context, item).await;
    }
}

pub(super) type PendingToolContext = tokio::sync::Mutex<Vec<AdditionalContextState>>;

/// Yields usable input with its context in order, then reports unsupported audio after valid siblings can be recorded.
fn recordable_inputs<'a>(
    model_info: &ModelInfo,
    initial_input: &'a [TurnInput],
    pending_input: &'a [InputQueueEntry],
    initial_context: Option<&'a SubmittedAdditionalContext>,
) -> impl Iterator<Item = CodexResult<(Cow<'a, TurnInput>, Option<&'a SubmittedAdditionalContext>)>>
{
    let input = initial_input
        .iter()
        .enumerate()
        .map(move |(index, item)| (item, initial_context.filter(|_| index == 0)))
        .chain(pending_input.iter().map(InputQueueEntry::input_and_context));
    let rejected_audio = !model_info.input_modalities.contains(&InputModality::Audio)
        && input
            .clone()
            .any(|(item, _)| turn_input_has_uploaded_audio_file(item));
    input
        .filter_map(move |(item, context)| {
            let mut item = Cow::Borrowed(item);
            if rejected_audio
                && turn_input_has_uploaded_audio_file(&item)
                && let TurnInput::UserInput { content, .. } = item.to_mut()
            {
                content.retain(|part| !part.is_uploaded_audio_file());
                if content.is_empty() {
                    return None;
                }
            }
            Some(Ok((item, context)))
        })
        .chain(rejected_audio.then(|| Err(unsupported_uploaded_audio_error())))
}

pub(super) fn turn_input_has_uploaded_audio_file(input: &TurnInput) -> bool {
    matches!(input, TurnInput::UserInput { content, .. } if content.iter().any(ResolvedUserInput::is_uploaded_audio_file))
}

pub(super) fn unsupported_uploaded_audio_error() -> CodexErr {
    CodexErr::UnsupportedOperation(
        "The selected model does not support uploaded audio. Choose an audio-capable model or remove the attachment.".to_string(),
    )
}
