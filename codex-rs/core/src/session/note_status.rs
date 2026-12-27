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
use codex_protocol::models::ContentItem;
use codex_protocol::models::ResponseItem;
use codex_protocol::openai_models::ModelInfo;
use std::collections::HashSet;

const SAVE_REQUEST: &str =
    "This context has reached its limit and must be replaced by a fresh window.";

/// Room for the save request, the note and the model's reply.
const SAVE_ROOM_TOKENS: i64 = 8_000;

/// Present while an automatic reset waits for a note. Other direct tools wait too.
pub(crate) struct SavingNote;

/// Present once the agent reads its notes while a reset waits.
pub(crate) struct ReadNoteFirst;

/// Present in a fresh window until the agent reads its note or one other tool call is refused.
pub(crate) struct UnreadNote;

/// Reset without a note after this many ignored requests, so a turn cannot get stuck.
/// Reading a note before updating it earns one more, however many reads there are.
const MAX_SAVE_REQUESTS: usize = 2;

/// Model responses seen at each save request in this turn. A final answer ends the
/// turn, so it does not count against the next one.
#[derive(Clone, Default)]
pub(crate) struct SaveRequests(Vec<u64>);

impl SaveRequests {
    fn of(turn: &TurnContext) -> Self {
        turn.extension_data
            .get::<Self>()
            .map(|requests| requests.as_ref().clone())
            .unwrap_or_default()
    }

    /// Also gives up in a third turn, so a chat whose turns end without a save can reset.
    fn exhausted(&self, turn: &TurnContext, response: u64, save_turns: usize) -> bool {
        if self.0.is_empty() && save_turns >= MAX_SAVE_REQUESTS {
            return true;
        }
        let read_note = turn.extension_data.get::<ReadNoteFirst>().is_some();
        self.0.len() >= MAX_SAVE_REQUESTS + usize::from(read_note)
            && self.0.last() != Some(&response)
    }
}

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
                "No note is saved in this window. Save one with memo.write_file. Writing replaces the whole file, so keep what still matters from earlier notes, including for later requests."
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

/// Turns in this window that asked for a note since the last save. Counting them from
/// history keeps the count across a cold resume.
fn unanswered_save_turns(owner: ThreadId, items: &[ResponseItemEnvelope]) -> usize {
    items
        .iter()
        .rev()
        .take_while(|item| !saves_note(item, owner))
        .filter(|item| {
            matches!(item.item.as_ref(), ResponseItem::Message { role, content, .. }
                if role == "developer" && content.iter().any(|part| {
                    matches!(part, ContentItem::InputText { text } if text.starts_with(SAVE_REQUEST))
                }))
        })
        .filter_map(|item| item.item.turn_id())
        .collect::<HashSet<_>>()
        .len()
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

impl TurnContext {
    /// Native runtimes reach these tools only through `direct_tool`, so name that call.
    pub(crate) fn with_note_tool_names(&self, message: impl Into<String>) -> String {
        let mut message = message.into();
        if self.local_notes_available
            && crate::external_runtime::is_native_model(&self.capture_current_model_info().slug)
        {
            message.push_str(
                " Call these tools through direct_tool, with name memo__write_file, memo__read_file or new_context.",
            );
        }
        message
    }
}

impl Session {
    #[tracing::instrument(level = "trace", skip_all)]
    pub(crate) async fn record_model_response(&self) {
        self.state.lock().await.model_responses += 1;
    }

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
        let save_turns = unanswered_save_turns(self.thread_id(), items);
        turn.local_notes_available
            && NoteStatus::of(self.thread_id(), items).needs_save()
            && !SaveRequests::of(turn).exhausted(turn, state.model_responses, save_turns)
    }

    #[tracing::instrument(level = "trace", skip_all)]
    pub(crate) async fn request_note(&self, turn: &TurnContext) -> SaveRequest {
        let state = self.state.lock().await;
        let items = state.history.annotated_items();
        let status = NoteStatus::of(self.thread_id(), items);
        let save_turns = unanswered_save_turns(self.thread_id(), items);
        let mut requests = SaveRequests::of(turn);
        if !turn.local_notes_available
            || !status.needs_save()
            || requests.exhausted(turn, state.model_responses, save_turns)
        {
            turn.extension_data.remove::<SavingNote>();
            return SaveRequest::Proceed;
        }
        if requests.0.last() == Some(&state.model_responses) {
            return SaveRequest::Asked;
        }
        requests.0.push(state.model_responses);
        turn.extension_data.insert(requests);
        turn.extension_data.insert(SavingNote);
        SaveRequest::Ask(TokenBudgetReminder::from_message(turn.with_note_tool_names(format!(
            "{SAVE_REQUEST} {} Do this now, as your only action: record the goal, decisions, progress, evidence pointers and next steps. Other tools wait until the reset. After the save succeeds, call new_context. The current request continues in the fresh window.",
            status.describe()
        ))))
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
