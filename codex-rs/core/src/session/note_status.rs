//! Save-first context resets. The note status comes from the current window's saved
//! history, so it survives a cold resume and clears with each fresh window.
use super::session::Session;
use super::turn_context::TurnContext;
use crate::context::ContextualUserFragment;
use crate::context::TokenBudgetReminder;
use codex_features::Feature;
use codex_history::ResponseItemEnvelope;
use codex_protocol::ThreadId;
use codex_protocol::items::MemoActivity;
use codex_protocol::items::MemoDetail;
use codex_protocol::models::ResponseItem;
use codex_protocol::openai_models::ModelInfo;
use std::collections::HashSet;

/// Room for the save request, the note and the model's reply.
const SAVE_ROOM_TOKENS: i64 = 8_000;

/// Present while an automatic reset waits for a note. Other direct tools wait too.
pub(crate) struct SavingNote;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NoteStatus {
    /// The window holds no work that a reset could lose.
    NoWork,
    Missing,
    Stale,
    /// The save is the latest action in the window.
    Current,
}

impl NoteStatus {
    fn of(owner: ThreadId, items: &[ResponseItemEnvelope]) -> Self {
        let mut status = Self::NoWork;
        // A refused reset is not work: it must not make the note stale.
        let mut resets = HashSet::new();
        for item in items {
            if saves_note(item, owner) {
                status = Self::Current;
                continue;
            }
            let work = match item.item.as_ref() {
                ResponseItem::FunctionCall { name, call_id, .. } if name == "new_context" => {
                    resets.insert(call_id.as_str());
                    false
                }
                ResponseItem::FunctionCallOutput {
                    call_id: Some(call_id),
                    ..
                } => !resets.contains(call_id.as_str()),
                ResponseItem::FunctionCall { .. }
                | ResponseItem::CustomToolCall { .. }
                | ResponseItem::CustomToolCallOutput { .. }
                | ResponseItem::LocalShellCall { .. }
                | ResponseItem::WebSearchCall { .. }
                | ResponseItem::ImageGenerationCall { .. }
                | ResponseItem::AgentMessage { .. } => true,
                message => crate::context::is_user_authorization_message(message),
            };
            if work {
                status = match status {
                    Self::NoWork | Self::Missing => Self::Missing,
                    Self::Stale | Self::Current => Self::Stale,
                };
            }
        }
        status
    }

    pub(crate) fn needs_save(self) -> bool {
        matches!(self, Self::Missing | Self::Stale)
    }

    pub(crate) fn describe(self) -> &'static str {
        match self {
            Self::NoWork | Self::Missing => {
                "No note is saved in this window. Save one with memo.write_file."
            }
            Self::Stale => "Work has changed since your last note. Update it with memo.write_file.",
            Self::Current => "Your note is current.",
        }
    }
}

/// A confirmed save of the agent's own note. An empty write or append saves nothing.
pub(super) fn saves_note(item: &ResponseItemEnvelope, owner: ThreadId) -> bool {
    item.memo_record(owner).is_some_and(|record| {
        record.activity == MemoActivity::NoteUpdated
            && !matches!(
                record.detail,
                Some(MemoDetail::Write { bytes: 0, .. } | MemoDetail::Append { bytes: 0, .. })
            )
    })
}

pub(crate) enum SaveRequest {
    Ask(TokenBudgetReminder),
    /// Already asked; the model has not responded yet.
    Asked,
    /// Reset now: the note is current, cannot be saved, or was not saved after two requests.
    Proceed,
}

/// Whether the old window can still hold the save itself.
pub(crate) fn fits_save(tokens: i64, max: i64) -> bool {
    tokens.saturating_add(SAVE_ROOM_TOKENS.min(max / 20)) <= max
}

impl Session {
    #[tracing::instrument(level = "trace", skip_all)]
    pub(crate) async fn note_status(&self) -> NoteStatus {
        let state = self.state.lock().await;
        NoteStatus::of(self.thread_id(), state.history.annotated_items())
    }

    /// Whether an automatic reset still has to wait for a note.
    #[tracing::instrument(level = "trace", skip_all)]
    pub(crate) async fn awaiting_note(&self, turn: &TurnContext) -> bool {
        let state = self.state.lock().await;
        let items = state.history.annotated_items();
        turn.local_notes_available
            && NoteStatus::of(self.thread_id(), items).needs_save()
            && !state.save_requests_exhausted(model_responses(items))
    }

    #[tracing::instrument(level = "trace", skip_all)]
    pub(crate) async fn request_note(&self, turn: &TurnContext) -> SaveRequest {
        let mut state = self.state.lock().await;
        let items = state.history.annotated_items();
        let status = NoteStatus::of(self.thread_id(), items);
        let responses = model_responses(items);
        let claim = (turn.local_notes_available && status.needs_save())
            .then(|| state.claim_save_request(responses))
            .flatten();
        match claim {
            Some(true) => {}
            Some(false) => return SaveRequest::Asked,
            None => {
                turn.extension_data.remove::<SavingNote>();
                return SaveRequest::Proceed;
            }
        }
        turn.extension_data.insert(SavingNote);
        SaveRequest::Ask(TokenBudgetReminder::from_message(format!(
            "This context has reached its limit and must be replaced by a fresh window. {} Do this now, as your only action: record the goal, decisions, progress, evidence pointers and next steps. Other tools wait until the reset. After the save succeeds, call new_context. The current request continues in the fresh window.",
            status.describe()
        )))
    }

    /// Whether `model` can take the current history, `pending_tokens` and the save. The
    /// working window is usually smaller than the model's maximum, so use that room.
    #[tracing::instrument(level = "trace", skip_all)]
    pub(crate) async fn has_room_to_save(
        &self,
        turn: &TurnContext,
        model: &ModelInfo,
        pending_tokens: i64,
    ) -> bool {
        let active = self
            .state
            .lock()
            .await
            .history
            .total_token_usage_for_compaction(
                turn.config
                    .features
                    .enabled(Feature::FileImageTokenAccounting),
            );
        model
            .usable_context_window_with_override(model.max_context_window)
            .is_none_or(|max| fits_save(active.saturating_add(pending_tokens), max))
    }

    /// Hold an automatic HTTP reset while `next_model` can still save a note.
    #[tracing::instrument(level = "trace", skip_all)]
    pub(super) async fn hold_reset_for_note(
        &self,
        turn: &TurnContext,
        next_model: &ModelInfo,
        pending_tokens: i64,
    ) -> bool {
        if !self
            .has_room_to_save(turn, next_model, pending_tokens)
            .await
        {
            turn.extension_data.remove::<SavingNote>();
            return false;
        }
        match self.request_note(turn).await {
            SaveRequest::Ask(request) => {
                self.record_conversation_items(
                    turn,
                    next_model,
                    &[ContextualUserFragment::into(request)],
                )
                .await;
                true
            }
            SaveRequest::Asked => true,
            SaveRequest::Proceed => false,
        }
    }
}

/// Counts model output, so repeated checks before the next response are not new requests.
/// Reading a note before updating it does not count as ignoring the request.
fn model_responses(items: &[ResponseItemEnvelope]) -> usize {
    items
        .iter()
        .filter(|item| match item.item.as_ref() {
            ResponseItem::Message { role, .. } => role == "assistant",
            ResponseItem::FunctionCall { namespace, .. } => {
                namespace.as_deref() != Some("memo") || item.is_memo_write_request()
            }
            ResponseItem::CustomToolCall { .. } => true,
            _ => false,
        })
        .count()
}
