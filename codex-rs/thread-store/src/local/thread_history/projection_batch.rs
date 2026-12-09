use std::collections::HashMap;

use codex_app_server_protocol::ThreadItemPayload;
use codex_protocol::models::MessagePhase;

use crate::ThreadStoreResult;

use super::thread_history_error;

pub(super) const ITEM_INSERT_BATCH_SIZE: usize = 32;
const MAX_TRACKED_TURNS: usize = 4096;

macro_rules! insert_thread_items_sql {
    ($values:expr) => {
        concat!(
            "INSERT INTO thread_items (thread_id, turn_id, item_id, rollout_ordinal, ",
            "updated_at_ordinal, created_at_ms, started_at_ms, completed_at_ms, item_type, ",
            "item_json) VALUES ",
            $values,
            " ON CONFLICT(thread_id, turn_id, item_id) DO UPDATE SET ",
            "updated_at_ordinal = excluded.updated_at_ordinal, ",
            "started_at_ms = COALESCE(thread_items.started_at_ms, excluded.started_at_ms), ",
            "completed_at_ms = COALESCE(thread_items.completed_at_ms, excluded.completed_at_ms), ",
            "item_type = excluded.item_type, ",
            "item_json = excluded.item_json",
        )
    };
}

const INSERT_THREAD_ITEM_SQL: &str = insert_thread_items_sql!("(?,?,?,?,?,?,?,?,?,?)");

const INSERT_THREAD_ITEMS_32_SQL: &str = insert_thread_items_sql!(concat!(
    "(?,?,?,?,?,?,?,?,?,?),(?,?,?,?,?,?,?,?,?,?),(?,?,?,?,?,?,?,?,?,?),(?,?,?,?,?,?,?,?,?,?),",
    "(?,?,?,?,?,?,?,?,?,?),(?,?,?,?,?,?,?,?,?,?),(?,?,?,?,?,?,?,?,?,?),(?,?,?,?,?,?,?,?,?,?),",
    "(?,?,?,?,?,?,?,?,?,?),(?,?,?,?,?,?,?,?,?,?),(?,?,?,?,?,?,?,?,?,?),(?,?,?,?,?,?,?,?,?,?),",
    "(?,?,?,?,?,?,?,?,?,?),(?,?,?,?,?,?,?,?,?,?),(?,?,?,?,?,?,?,?,?,?),(?,?,?,?,?,?,?,?,?,?),",
    "(?,?,?,?,?,?,?,?,?,?),(?,?,?,?,?,?,?,?,?,?),(?,?,?,?,?,?,?,?,?,?),(?,?,?,?,?,?,?,?,?,?),",
    "(?,?,?,?,?,?,?,?,?,?),(?,?,?,?,?,?,?,?,?,?),(?,?,?,?,?,?,?,?,?,?),(?,?,?,?,?,?,?,?,?,?),",
    "(?,?,?,?,?,?,?,?,?,?),(?,?,?,?,?,?,?,?,?,?),(?,?,?,?,?,?,?,?,?,?),(?,?,?,?,?,?,?,?,?,?),",
    "(?,?,?,?,?,?,?,?,?,?),(?,?,?,?,?,?,?,?,?,?),(?,?,?,?,?,?,?,?,?,?),(?,?,?,?,?,?,?,?,?,?)",
));

enum TurnFinalAnswerState {
    None,
    Single(String),
    Ambiguous,
}

/// Tracks per-turn item observations during an uninterrupted cold projection from byte 0 so
/// turns with no pre-start items or one unambiguous `FinalAnswer` item can skip the
/// fallback summary-backfill scan while falling back conservatively on any duplicate, overwrite,
/// pre-start item, replay, or budget exhaustion.
pub(in super::super) struct FreshThreadTurnTracker {
    turns: Option<HashMap<String, TurnFinalAnswerState>>,
}

impl FreshThreadTurnTracker {
    pub(in super::super) fn for_start_offset(start_offset: u64) -> Self {
        Self {
            turns: (start_offset == 0).then(HashMap::new),
        }
    }

    pub(super) fn disabled() -> Self {
        Self { turns: None }
    }

    pub(super) fn reconcile_checkpoint(
        &mut self,
        checkpoint_offset: Option<i64>,
        start_offset: i64,
    ) {
        if checkpoint_offset.is_some_and(|offset| offset > start_offset || start_offset == 0) {
            self.turns = None;
        }
    }

    pub(super) fn record_item(
        &mut self,
        turn_id: &str,
        item_id: &str,
        payload: &ThreadItemPayload,
    ) {
        let Some(turns) = self.turns.as_mut() else {
            return;
        };
        let is_final_answer = matches!(
            payload,
            ThreadItemPayload::AgentMessage {
                phase: Some(MessagePhase::FinalAnswer),
                ..
            }
        );
        if let Some(state) = turns.get_mut(turn_id) {
            match state {
                TurnFinalAnswerState::None => {
                    if is_final_answer {
                        *state = TurnFinalAnswerState::Single(item_id.to_string());
                    }
                }
                TurnFinalAnswerState::Single(existing_id) => {
                    if is_final_answer || existing_id == item_id {
                        *state = TurnFinalAnswerState::Ambiguous;
                    }
                }
                TurnFinalAnswerState::Ambiguous => {}
            }
            return;
        }
        if turns.len() >= MAX_TRACKED_TURNS {
            self.turns = None;
            return;
        }
        let initial_state = if is_final_answer {
            TurnFinalAnswerState::Single(item_id.to_string())
        } else {
            TurnFinalAnswerState::None
        };
        turns.insert(turn_id.to_string(), initial_state);
    }

    pub(super) fn mark_turn_ambiguous(&mut self, turn_id: &str) {
        if let Some(turns) = self.turns.as_mut()
            && let Some(state) = turns.get_mut(turn_id)
        {
            *state = TurnFinalAnswerState::Ambiguous;
        }
    }

    pub(super) fn is_turn_known_item_free(&self, turn_id: &str) -> bool {
        self.turns
            .as_ref()
            .is_some_and(|turns| !turns.contains_key(turn_id))
    }

    pub(super) fn has_unique_final_answer(&self, turn_id: &str, final_item_id: &str) -> bool {
        self.turns.as_ref().is_some_and(|turns| {
            matches!(
                turns.get(turn_id),
                Some(TurnFinalAnswerState::Single(tracked_id)) if tracked_id == final_item_id
            )
        })
    }
}

pub(super) struct PendingItemInsert {
    pub(super) turn_id: String,
    pub(super) item_id: String,
    pub(super) rollout_ordinal: i64,
    pub(super) created_at_ms: i64,
    pub(super) started_at_ms: Option<i64>,
    pub(super) completed_at_ms: Option<i64>,
    pub(super) item_type: &'static str,
    pub(super) item_json: String,
}

fn bind_item_insert<'q>(
    query: sqlx::query::Query<'q, sqlx::Sqlite, sqlx::sqlite::SqliteArguments>,
    thread_id: &'q str,
    row: &'q PendingItemInsert,
) -> sqlx::query::Query<'q, sqlx::Sqlite, sqlx::sqlite::SqliteArguments> {
    query
        .bind(thread_id)
        .bind(row.turn_id.as_str())
        .bind(row.item_id.as_str())
        .bind(row.rollout_ordinal)
        .bind(row.rollout_ordinal)
        .bind(row.created_at_ms)
        .bind(row.started_at_ms)
        .bind(row.completed_at_ms)
        .bind(row.item_type)
        .bind(row.item_json.as_str())
}

pub(super) async fn flush_pending_items(
    transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    thread_id: &str,
    pending_items: &mut Vec<PendingItemInsert>,
) -> ThreadStoreResult<()> {
    if pending_items.is_empty() {
        return Ok(());
    }
    let mut offset = 0;
    while offset + ITEM_INSERT_BATCH_SIZE <= pending_items.len() {
        let mut query = sqlx::query(INSERT_THREAD_ITEMS_32_SQL);
        for row in &pending_items[offset..offset + ITEM_INSERT_BATCH_SIZE] {
            query = bind_item_insert(query, thread_id, row);
        }
        query
            .execute(&mut **transaction)
            .await
            .map_err(thread_history_error)?;
        offset += ITEM_INSERT_BATCH_SIZE;
    }
    for row in &pending_items[offset..] {
        bind_item_insert(sqlx::query(INSERT_THREAD_ITEM_SQL), thread_id, row)
            .execute(&mut **transaction)
            .await
            .map_err(thread_history_error)?;
    }
    pending_items.clear();
    Ok(())
}

pub(super) fn thread_item_type(payload: &ThreadItemPayload) -> &'static str {
    match payload {
        ThreadItemPayload::UserMessage { .. } => "userMessage",
        ThreadItemPayload::HookPrompt { .. } => "hookPrompt",
        ThreadItemPayload::InterAgentMessage { .. } => "interAgentMessage",
        ThreadItemPayload::AgentMessage { .. } => "agentMessage",
        ThreadItemPayload::FunctionCallOutput { .. } => "functionCallOutput",
        ThreadItemPayload::Plan { .. } => "plan",
        ThreadItemPayload::Reasoning { .. } => "reasoning",
        ThreadItemPayload::CommandExecution { .. } => "commandExecution",
        ThreadItemPayload::FileChange { .. } => "fileChange",
        ThreadItemPayload::McpToolCall { .. } => "mcpToolCall",
        ThreadItemPayload::DynamicToolCall { .. } => "dynamicToolCall",
        ThreadItemPayload::CollabAgentToolCall { .. } => "collabAgentToolCall",
        ThreadItemPayload::SubAgentActivity { .. } => "subAgentActivity",
        ThreadItemPayload::WebSearch(_) => "webSearch",
        ThreadItemPayload::ImageView { .. } => "imageView",
        ThreadItemPayload::Sleep(_) => "sleep",
        ThreadItemPayload::ImageGeneration(_) => "imageGeneration",
        ThreadItemPayload::EnteredReviewMode { .. } => "enteredReviewMode",
        ThreadItemPayload::ExitedReviewMode { .. } => "exitedReviewMode",
        ThreadItemPayload::ContextCompaction { .. } => "contextCompaction",
    }
}
