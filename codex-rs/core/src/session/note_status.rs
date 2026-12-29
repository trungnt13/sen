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
use codex_protocol::items::MemoRecord;
use codex_protocol::models::ContentItem;
use codex_protocol::models::ResponseItem;
use codex_protocol::openai_models::ModelInfo;
use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;

const SAVE_REQUEST: &str =
    "This context has reached its limit and must be replaced by a fresh window.";

/// Room for the save request, the note and the model's reply.
const SAVE_ROOM_TOKENS: i64 = 8_000;

/// Present while an automatic reset waits for a note. Other operations wait too.
#[derive(Default)]
pub(crate) struct SavingNote(AtomicBool);

/// One refusal is available in a fresh window until the agent reads its note.
#[derive(Default)]
pub(crate) struct UnreadNote(AtomicBool);

/// A cell is subject only to the recovery guards that were active when it started.
#[derive(Clone, Default)]
pub(crate) struct NoteGuardScope {
    pub(crate) saving: Option<Arc<SavingNote>>,
    unread: Option<Arc<UnreadNote>>,
}

impl NoteGuardScope {
    pub(crate) fn capture(turn: &TurnContext) -> Self {
        Self {
            saving: turn.extension_data.get(),
            unread: turn
                .extension_data
                .get::<UnreadNote>()
                .filter(|guard| !guard.0.load(Ordering::Relaxed)),
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.saving.is_none() && self.unread.is_none()
    }

    pub(crate) fn retain_active(mut self, active: &Self) -> Self {
        self.saving = self.saving.filter(|original| {
            active
                .saving
                .as_ref()
                .is_some_and(|active| Arc::ptr_eq(active, original))
        });
        self.unread = self.unread.filter(|original| {
            active
                .unread
                .as_ref()
                .is_some_and(|active| Arc::ptr_eq(active, original))
        });
        self
    }

    pub(crate) fn consume_unread(&self) -> bool {
        self.unread
            .as_ref()
            .is_some_and(|guard| !guard.0.swap(true, Ordering::Relaxed))
    }

    pub(crate) fn confirm_read(&self) {
        if let Some(guard) = &self.saving {
            guard.0.store(true, Ordering::Relaxed);
        }
        self.consume_unread();
    }
}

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
        let read_note = turn
            .extension_data
            .get::<SavingNote>()
            .is_some_and(|guard| guard.0.load(Ordering::Relaxed));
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
    /// Return freshness and the history since the last certified checkpoint.
    /// A receipt alone must not restart the automatic reset's retry allowance.
    pub(super) fn scan(
        owner: ThreadId,
        items: &[ResponseItemEnvelope],
    ) -> (Self, &[ResponseItemEnvelope], Option<&str>) {
        let mut certified = None;
        let mut since_save = items;
        let mut status = Self::NoWork;
        // A refused reset is not work: it must not make the note stale.
        let mut resets = HashSet::new();
        // A wait can deliver a save long after it happened. Only an unbroken
        // sequence of observations of the originating exec can certify that save.
        let mut active_exec = None;
        let mut pending_save = None;
        for (index, item) in items.iter().enumerate() {
            if item.memo_record(owner).is_some_and(MemoRecord::saves_note) {
                status = Self::Current;
                certified = None;
                since_save = &items[index + 1..];
                active_exec = None;
                continue;
            }
            let work = match item.item.as_ref() {
                ResponseItem::FunctionCall {
                    name,
                    call_id,
                    namespace,
                    ..
                } if namespace.as_deref().is_none_or(|ns| ns == "functions")
                    && name == "new_context" =>
                {
                    resets.insert(call_id.as_str());
                    false
                }
                ResponseItem::FunctionCall {
                    name, namespace, ..
                } if namespace.as_deref().is_none_or(|ns| ns == "functions")
                    && name == crate::tools::code_mode::WAIT_TOOL_NAME =>
                {
                    false
                }
                ResponseItem::FunctionCall {
                    name,
                    namespace,
                    call_id,
                    ..
                }
                | ResponseItem::CustomToolCall {
                    name,
                    namespace,
                    call_id,
                    ..
                } if namespace.as_deref().is_none_or(|ns| ns == "functions")
                    && name == crate::tools::code_mode::PUBLIC_TOOL_NAME =>
                {
                    active_exec = Some(call_id.as_str());
                    pending_save = None;
                    true
                }
                ResponseItem::FunctionCallOutput {
                    call_id: Some(call_id),
                    ..
                }
                | ResponseItem::CustomToolCallOutput { call_id, .. } => {
                    if resets.contains(call_id.as_str()) {
                        continue;
                    }
                    let metadata = item.metadata.as_ref();
                    let origin = metadata
                        .and_then(|m| m.waited_exec.as_deref())
                        .unwrap_or(call_id.as_str());
                    if let Some(receipt) = item
                        .memo_receipts(owner)
                        .rfind(|r| r.record.activity == MemoActivity::NoteUpdated)
                    {
                        status = Self::Stale;
                        pending_save = receipt
                            .record
                            .saves_note()
                            .then_some(receipt.call_id.as_str());
                    }
                    if active_exec != Some(origin) {
                        active_exec = None;
                    } else if pending_save.is_some()
                        && pending_save == metadata.and_then(|m| m.observed_memo_save.as_deref())
                    {
                        status = Self::Current;
                        certified = pending_save;
                        since_save = &items[index + 1..];
                        active_exec = None;
                        continue;
                    }
                    true
                }
                ResponseItem::FunctionCall { .. }
                | ResponseItem::CustomToolCall { .. }
                | ResponseItem::LocalShellCall { .. }
                | ResponseItem::WebSearchCall { .. }
                | ResponseItem::ImageGenerationCall { .. }
                | ResponseItem::AgentMessage { .. } => {
                    active_exec = None;
                    true
                }
                message if crate::context::is_user_authorization_message(message) => {
                    active_exec = None;
                    true
                }
                _ => false,
            };
            if work {
                status = match status {
                    Self::NoWork | Self::Missing => Self::Missing,
                    Self::Stale | Self::Current => Self::Stale,
                };
            }
        }
        (status, since_save, certified)
    }

    pub(crate) fn needs_save(self) -> bool {
        matches!(self, Self::Missing | Self::Stale)
    }

    pub(crate) fn describe(self) -> &'static str {
        match self {
            Self::NoWork | Self::Missing => {
                "No note is saved in this window. Save one with tools.memo__write_file inside exec. Writing replaces the whole file, so keep what still matters from earlier notes, including for later requests."
            }
            Self::Stale => {
                "Work has changed since your last note. Update it with tools.memo__write_file inside exec."
            }
            Self::Current => "Your note is current.",
        }
    }
}

/// The latest update on this observation. An empty update can erase an earlier checkpoint.
pub(super) fn latest_note_update(
    item: &ResponseItemEnvelope,
    owner: ThreadId,
) -> Option<MemoRecord> {
    item.memo_receipts(owner)
        .map(|receipt| receipt.record)
        .chain(item.memo_record(owner))
        .rfind(|record| record.activity == MemoActivity::NoteUpdated)
}

/// Turns in this window that asked for a note since the last save. Counting them from
/// history keeps the count across a cold resume.
fn unanswered_save_turns(items: &[ResponseItemEnvelope]) -> usize {
    items
        .iter()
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
    /// Keep the reset separate from the nested calls that save and restore notes.
    pub(crate) fn with_note_tool_names(
        &self,
        model: &ModelInfo,
        message: impl Into<String>,
    ) -> String {
        let mut message = message.into();
        if self.local_notes_available(model) {
            message = message
                .replace("memo.write_file", "tools.memo__write_file inside exec")
                .replace("memo.read_file", "tools.memo__read_file inside exec");
            if crate::external_runtime::is_native_model(&model.slug) {
                message.push_str(" Call new_context separately via direct_tool.");
            }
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
    pub(crate) async fn exclude_note_writes(&self) -> Option<tokio::sync::OwnedMutexGuard<()>> {
        let notes = self
            .services
            .thread_extension_data
            .get::<super::token_budget::HistoryNotesAvailable>()?;
        Some(Arc::clone(&notes.writes).lock_owned().await)
    }

    #[tracing::instrument(level = "trace", skip_all)]
    pub(crate) async fn checkpoint_matches(&self, certified: Option<&str>) -> bool {
        let Some(notes) = self
            .services
            .thread_extension_data
            .get::<super::token_budget::HistoryNotesAvailable>()
        else {
            return true;
        };
        match (notes.latest_write)().await {
            Ok(Some(latest)) => Some(latest.as_str()) == certified,
            Ok(None) => true,
            Err(error) => {
                tracing::warn!(%error, "Cannot verify the latest checkpoint");
                false
            }
        }
    }

    #[tracing::instrument(level = "trace", skip_all)]
    async fn note_snapshot(&self) -> (NoteStatus, usize, u64) {
        let state = self.state.lock().await;
        let (mut status, since_save, certified) =
            NoteStatus::scan(self.thread_id(), state.history.annotated_items());
        let save_turns = unanswered_save_turns(since_save);
        let responses = state.model_responses;
        let certified = certified.map(str::to_owned);
        drop(state);
        if status == NoteStatus::Current && !self.checkpoint_matches(certified.as_deref()).await {
            status = NoteStatus::Stale;
        }
        (status, save_turns, responses)
    }

    pub(crate) async fn note_status(&self) -> NoteStatus {
        self.note_snapshot().await.0
    }

    /// Whether an automatic reset still has to wait for a note.
    #[tracing::instrument(level = "trace", skip_all)]
    pub(crate) async fn awaiting_note(&self, turn: &TurnContext) -> bool {
        let (status, save_turns, responses) = self.note_snapshot().await;
        turn.local_notes_available(&turn.capture_current_model_info())
            && status.needs_save()
            && !SaveRequests::of(turn).exhausted(turn, responses, save_turns)
    }

    #[tracing::instrument(level = "trace", skip_all)]
    pub(crate) async fn request_note(&self, turn: &TurnContext, model: &ModelInfo) -> SaveRequest {
        let (status, save_turns, responses) = self.note_snapshot().await;
        let mut requests = SaveRequests::of(turn);
        if !turn.local_notes_available(model)
            || !status.needs_save()
            || requests.exhausted(turn, responses, save_turns)
        {
            turn.extension_data.remove::<SavingNote>();
            return SaveRequest::Proceed;
        }
        if requests.0.last() == Some(&responses) {
            return SaveRequest::Asked;
        }
        requests.0.push(responses);
        turn.extension_data.insert(requests);
        turn.extension_data.get_or_init(SavingNote::default);
        SaveRequest::Ask(TokenBudgetReminder::from_message(turn.with_note_tool_names(model, format!(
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
        match self.request_note(turn, next_model).await {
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
