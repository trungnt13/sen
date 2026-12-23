//! Built-in footer uses the same cancellable audit read as the inspector.

use super::ChatWidget;
use crate::app::context_audit::Event;
use crate::app_event::AppEvent;
use codex_app_server_protocol::ThreadContextAuditResponse;
use codex_protocol::ThreadId;
use tokio::sync::watch;

#[derive(Default)]
pub(super) struct MementoStatus {
    pub(super) valid_for: Option<ThreadId>,
    pub(super) text: Option<String>,
    pub(super) activity_in_turn: bool,
    // Dropping the sender retires even an already queued result.
    pub(super) request: Option<watch::Sender<()>>,
}

impl ChatWidget {
    pub(crate) fn invalidate_memento_counts(&mut self) {
        self.memento_status = MementoStatus::default();
        self.refresh_status_line();
    }

    pub(super) fn request_memento_counts(&mut self) {
        if let Some(thread) = self.thread_id
            && self.memento_status.valid_for != Some(thread)
            && self.memento_status.request.is_none()
            && !self.statusline_disconnected
            && self.app_event_tx.view_focused()
        {
            if self.config.ephemeral {
                self.memento_status.valid_for = Some(thread);
                self.memento_status.text = Some("N?/?·R?·S?".into());
                return;
            }
            let (cancel, dismissed) = watch::channel(());
            self.memento_status.request = Some(cancel);
            self.app_event_tx
                .send(AppEvent::ContextAudit(Event::Counts(thread, dismissed)));
        }
    }

    pub(crate) fn show_memento_counts(&mut self, counts: ThreadContextAuditResponse) {
        let value = |n: Option<u64>| n.map_or_else(|| "?".into(), |n| n.to_string());
        let partial = if counts.data.is_empty() { "" } else { "*" };
        self.memento_status.valid_for = self.thread_id;
        self.memento_status.request = None;
        self.memento_status.text = Some(format!(
            "N{}/{}·R{}·S{}{partial}",
            value(counts.note_writes),
            value(counts.note_reads),
            value(counts.resets),
            value(counts.summaries)
        ));
        self.refresh_status_line();
    }
}
