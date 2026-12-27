//! Save-first context resets. The note status comes from the current window's saved
//! history, so it survives a cold resume and clears with each fresh window.
use super::session::Session;
use super::step_context::StepContext;
use super::turn_context::TurnContext;
use crate::context::ContextualUserFragment;
use crate::context::TokenBudgetReminder;
use codex_history::ResponseItemEnvelope;
use codex_protocol::ThreadId;
use codex_protocol::items::MemoActivity;
use codex_protocol::models::ResponseItem;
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
            if item.memo_activity(owner) == Some(MemoActivity::NoteUpdated) {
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

pub(crate) enum SaveRequest {
    Ask(TokenBudgetReminder),
    /// Already asked for this measurement; the model has not answered yet.
    Asked,
    /// Reset now: the note is current, cannot be saved, or was not saved after two requests.
    Proceed,
}

impl Session {
    #[tracing::instrument(level = "trace", skip_all)]
    pub(crate) async fn note_status(&self) -> NoteStatus {
        let state = self.state.lock().await;
        NoteStatus::of(self.thread_id(), state.history.annotated_items())
    }

    /// Whether an automatic reset still has to wait for a note.
    #[tracing::instrument(level = "trace", skip_all)]
    pub(crate) async fn awaiting_note(&self, turn: &TurnContext, active_tokens: i64) -> bool {
        turn.local_notes_available
            && self.note_status().await.needs_save()
            && !self
                .state
                .lock()
                .await
                .save_requests_exhausted(active_tokens)
    }

    #[tracing::instrument(level = "trace", skip_all)]
    pub(crate) async fn request_note(&self, step: &StepContext, active_tokens: i64) -> SaveRequest {
        let turn = &step.turn;
        let status = self.note_status().await;
        if !turn.local_notes_available || !status.needs_save() {
            turn.extension_data.remove::<SavingNote>();
            return SaveRequest::Proceed;
        }
        match self.state.lock().await.claim_save_request(active_tokens) {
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

    /// Hold an automatic HTTP reset while the model can still save a note. The working
    /// window is usually smaller than the model's maximum, so use that room if needed.
    #[tracing::instrument(level = "trace", skip_all)]
    pub(super) async fn hold_reset_for_note(
        &self,
        step: &StepContext,
        active_tokens: i64,
        pending_tokens: i64,
    ) -> bool {
        let model = &step.settings.model_info;
        let fits = model
            .usable_context_window_with_override(model.max_context_window)
            .is_none_or(|max| {
                active_tokens
                    .saturating_add(pending_tokens)
                    .saturating_add(SAVE_ROOM_TOKENS)
                    <= max
            });
        if !fits {
            step.turn.extension_data.remove::<SavingNote>();
            return false;
        }
        match self.request_note(step, active_tokens).await {
            SaveRequest::Ask(request) => {
                self.record_conversation_items(
                    &step.turn,
                    model,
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
