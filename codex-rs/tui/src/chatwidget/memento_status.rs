//! Cache for the opt-in Memento status item. Replays never request counts.

use super::ChatWidget;
use crate::app::context_audit::Event;
use crate::app_event::AppEvent;
use codex_protocol::ThreadId;
use uuid::Uuid;

#[derive(Debug, Default)]
pub(super) struct MementoStatus {
    pub(super) text: Option<String>,
    pub(super) dirty: bool,
    enabled: bool,
    pending: Option<Uuid>,
}

impl ChatWidget {
    pub(super) fn sync_memento_status(&mut self, enabled: bool) {
        if enabled {
            self.memento_status.enabled = true;
            self.request_memento_counts();
        } else {
            self.memento_status = MementoStatus::default();
        }
    }

    pub(super) fn refresh_memento_counts(&mut self) {
        if self.memento_status.enabled {
            // If a read is already running, one follow-up can observe this newer boundary.
            self.memento_status.dirty = true;
            self.request_memento_counts();
        }
    }

    fn request_memento_counts(&mut self) {
        let Some(thread_id) = self.thread_id else {
            return;
        };
        if self.statusline_disconnected
            || !self.app_event_tx.view_focused()
            || self.memento_status.pending.is_some()
            || (!self.memento_status.dirty && self.memento_status.text.is_some())
        {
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
