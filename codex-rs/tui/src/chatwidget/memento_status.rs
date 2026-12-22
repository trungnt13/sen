//! Cache for the built-in context footer. Reconcile activity once the turn is durable.

use super::ChatWidget;
use crate::app::context_audit::Event;
use crate::app_event::AppEvent;
use codex_protocol::ThreadId;
use uuid::Uuid;

#[derive(Debug, Default)]
pub(super) struct MementoStatus {
    pub(super) fresh_thread: Option<ThreadId>,
    pub(super) text: Option<String>,
    pub(super) dirty: bool,
    pub(super) activity_in_turn: bool,
    pending: Option<Uuid>,
}

impl ChatWidget {
    /// A revert keeps the thread ID but replaces the rollout. Retire queued
    /// replies as well as cached totals before requesting the retained prefix.
    pub(crate) fn invalidate_memento_counts(&mut self) {
        self.memento_status = MementoStatus::default();
        self.refresh_status_line();
        self.request_redraw();
    }

    pub(super) fn request_memento_counts(&mut self) {
        let Some(thread_id) = self.thread_id else {
            return;
        };
        if (!self.memento_status.dirty && self.memento_status.text.is_some())
            || self.memento_status.pending.is_some()
            || self.statusline_disconnected
            || !self.app_event_tx.view_focused()
        {
            return;
        }
        // The audit cannot attribute provider-managed history to SEN.
        if self.config.ephemeral
            || codex_protocol::openai_models::is_native_runtime_model(self.current_model())
        {
            self.memento_status.text = Some("C?·R?·S?".into());
            self.memento_status.dirty = false;
            return;
        }
        let request_id = Uuid::new_v4();
        self.memento_status.dirty = false;
        self.memento_status.pending = Some(request_id);
        self.app_event_tx
            .send(AppEvent::ContextAudit(Event::RefreshCounts {
                thread_id,
                request_id,
            }));
    }

    pub(crate) fn is_memento_count_request(&self, thread_id: ThreadId, request_id: Uuid) -> bool {
        self.thread_id == Some(thread_id) && self.memento_status.pending == Some(request_id)
    }

    pub(crate) fn cancel_parked_memento_count_request(
        &mut self,
        thread_id: ThreadId,
        request_id: Uuid,
    ) {
        if self.is_memento_count_request(thread_id, request_id) {
            self.memento_status.pending = None;
            self.memento_status.dirty = true;
        }
    }

    pub(crate) fn finish_memento_count_request(
        &mut self,
        thread_id: ThreadId,
        request_id: Uuid,
        text: String,
    ) {
        if !self.is_memento_count_request(thread_id, request_id) {
            return;
        }
        let changed = self.memento_status.text.as_deref() != Some(text.as_str());
        self.memento_status.pending = None;
        self.memento_status.text = Some(text);
        if self.app_event_tx.view_focused() {
            if changed {
                self.refresh_status_line();
                self.request_redraw();
            } else if self.memento_status.dirty {
                self.request_memento_counts();
            }
        }
    }
}
