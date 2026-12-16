//! Orders conversation inputs and records accepted audio for request recovery.
//! Explicit goal authorization becomes live only after its persistence barrier succeeds.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::PoisonError;

use crate::context::ContextualUserFragment;
use crate::context::UserGoalUpdate;
use codex_history::CodexHarnessMetadata;
use codex_history::ResponseItemEnvelope;
use codex_history::RetainedContextEvent;
use codex_history::RolloutItem;
use codex_protocol::models::ResponseItem;
use codex_thread_store::PersistContext;
use codex_utils_output_truncation::TruncationPolicy;
use tokio::sync::Semaphore;
use tokio_util::task::TaskTracker;
use tokio_util::task::task_tracker::TaskTrackerToken;

use super::Session;
use super::TurnContext;
use super::thread_settings;

/// Only unrecorded starts need a reservation; abandoned entries expire with the turn.
#[derive(Default)]
pub(super) struct PendingAssistantMessageOrders(pub(super) Mutex<HashMap<String, u64>>);

pub(super) struct CodeModeMessageTasks {
    tasks: Mutex<TaskTracker>,
    pub(super) communication_boundary: Arc<Semaphore>,
}

impl Default for CodeModeMessageTasks {
    fn default() -> Self {
        Self {
            tasks: Mutex::default(),
            communication_boundary: Arc::new(Semaphore::new(1)),
        }
    }
}

impl Session {
    /// Reserve before deriving display items, including plans, from the source message.
    /// Completion-only responses use the same path before publishing their text.
    pub(super) async fn reserve_assistant_message_order(
        &self,
        turn_context: &TurnContext,
        item: &ResponseItem,
    ) {
        if let ResponseItem::Message {
            id: Some(id), role, ..
        } = item
            && role == "assistant"
        {
            let mut state = self.state.lock().await;
            if !state
                .history
                .raw_items()
                .any(|item| item.id().is_some_and(|recorded_id| recorded_id == id))
            {
                turn_context
                    .extension_data
                    .get_or_init(PendingAssistantMessageOrders::default)
                    .0
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .entry(id.to_string())
                    .or_insert_with(|| state.history.reserve_input_order());
            }
        }
    }

    /// Records authorization without adding pending input or reopening an active turn.
    pub(crate) async fn record_user_goal_update(
        &self,
        update: UserGoalUpdate,
    ) -> std::io::Result<()> {
        let sub_id = self.next_internal_sub_id();
        let user_input_order = self.reserve_user_input_order().await;
        let _guard = thread_settings::acquire_persistence_lock(self).await;
        let mut item = ContextualUserFragment::into(update);
        Self::stamp_response_item_for_history(&mut item, &sub_id);
        self.assign_missing_response_item_id(&mut item);
        let mut item = ResponseItemEnvelope {
            item: item.into(),
            metadata: Some(
                CodexHarnessMetadata {
                    user_input_order: Some(user_input_order),
                    ..Default::default()
                }
                .into(),
            ),
        };
        if let Some(live_thread) = self.live_thread() {
            // Capture settings under the same permit as the instruction, including when a
            // goal creates the rollout. No fallible settings catch-up runs after publication.
            live_thread
                .append_items(&[
                    RolloutItem::EventMsg(thread_settings::applied_event(self).await),
                    RolloutItem::ResponseItem(item.clone()),
                ])
                .await
                .map_err(std::io::Error::other)?;
        }
        // A failed append or checkpoint must not change live authorization or its revision.
        self.try_ensure_rollout_materialized(PersistContext::ThreadPreparation)
            .await?;
        self.state.lock().await.history.record_annotated_items(
            std::slice::from_mut(&mut item),
            // This is a user message. Only tool outputs use the truncation policy.
            TruncationPolicy::Bytes(0),
        );
        self.send_raw_response_items(&sub_id, std::slice::from_ref(&item.item))
            .await;
        Ok(())
    }

    pub(crate) async fn reserve_user_input_order(&self) -> u64 {
        let _boundary = self
            .code_mode_message_tasks
            .communication_boundary
            .acquire()
            .await
            .unwrap_or_else(|_| unreachable!("communication boundary remains open"));
        let mut state = self.state.lock().await;
        self.invalidate_system1();
        state.history.reserve_input_order()
    }

    pub(super) async fn record_accepted_file_audio(
        &self,
        evidence: codex_history::AcceptedFileAudio,
    ) {
        let guard = thread_settings::acquire_persistence_lock(self).await;
        let mut event = RetainedContextEvent::AcceptedFileAudio {
            evidence: Arc::new(evidence),
        };
        let recorded = self
            .state
            .lock()
            .await
            .history
            .record_retained_context_for_persistence(&mut event);
        if recorded {
            self.persist_rollout_items(&[RolloutItem::RetainedContext(event)])
                .await;
        }
        drop(guard);
    }

    pub(crate) fn track_code_mode_message(&self) -> Option<TaskTrackerToken> {
        let tasks = self
            .code_mode_message_tasks
            .tasks
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        (!tasks.is_closed()).then(|| tasks.token())
    }

    pub(super) async fn drain_code_mode_messages(&self) {
        let tasks = {
            let tasks = self
                .code_mode_message_tasks
                .tasks
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            tasks.close();
            tasks.clone()
        };
        tasks.wait().await;
    }
}
