//! Bounded replay-buffer policy for per-thread app-server events.

use super::ServerNotification;
use super::ThreadBufferedEvent;
use super::ThreadEventStore;
use codex_app_server_protocol::CommandExecutionStatus;
use codex_app_server_protocol::ThreadItemPayload;
use std::borrow::Cow;
use std::collections::HashMap;

// Keep merged text finite so continued streaming still reaches bounded replay eviction.
const MAX_COALESCED_AGENT_MESSAGE_DELTA_BYTES: usize = 4 * 1024;
const MAX_BUFFERED_AGENT_MESSAGE_DELTA_BYTES: usize = 256 * 1024;

// Inline reviews announce the delegate turn but forward items under the
// parent ID. Scope the index to the active lifecycle, not the event's turn ID.
fn repeated_start(starts: &mut HashMap<String, i64>, notification: &ServerNotification) -> bool {
    match notification {
        ServerNotification::ItemStarted(start) => {
            starts.insert(start.item.id().to_owned(), start.started_at_ms)
                == Some(start.started_at_ms)
        }
        ServerNotification::ItemCompleted(end) => {
            starts.remove(end.item.id());
            false
        }
        _ => false,
    }
}

impl ThreadEventStore {
    /// Resume can reissue unfinished items with updated output, even after Esc.
    /// Index their original start timestamps only for the turn being resumed.
    pub(super) fn track_live_starts(&mut self) {
        let Some(id) = self.active_turn_id.as_ref() else {
            return;
        };
        self.live_starts.get_or_insert_with(|| {
            let mut starts = HashMap::new();
            if let Some(turn) = self.turns.iter().rev().find(|turn| turn.id == *id) {
                for item in &turn.items {
                    // Replay opens running command rows itself. Other items such
                    // as patches can still need the start to render their diff.
                    if let ThreadItemPayload::CommandExecution {
                        id,
                        status: CommandExecutionStatus::InProgress,
                        ..
                    } = &item.payload
                        && let Some(at) = item.started_at_ms
                        && item.completed_at_ms.is_none()
                    {
                        starts.insert(id.clone(), at);
                    }
                }
            }
            let mut events = self.buffer.iter();
            if let Some(start) = events.clone().rposition(|event| {
                matches!(event, ThreadBufferedEvent::Notification(n)
                    if matches!(n.as_ref(), ServerNotification::TurnStarted(t) if t.turn.id == *id))
            }) {
                events.nth(start);
            }
            for event in events {
                if let ThreadBufferedEvent::Notification(n) = event {
                    repeated_start(&mut starts, n);
                }
            }
            starts
        });
    }

    pub(super) fn repeated_live_start(&mut self, notification: &ServerNotification) -> bool {
        self.live_starts
            .as_mut()
            .is_some_and(|starts| repeated_start(starts, notification))
    }

    pub(super) fn push_replay_notification(&mut self, notification: Cow<'_, ServerNotification>) {
        // Live observers see every rename. Replay only needs the final title in
        // each run, but a refresh can discard the prefix independently of the tail.
        if let ServerNotification::ThreadNameUpdated(update) = notification.as_ref()
            && self.attachment_prefix != Some(self.buffer.len())
            && let Some(ThreadBufferedEvent::Notification(last)) = self.buffer.back_mut()
            && let ServerNotification::ThreadNameUpdated(previous) = last.as_ref()
            && previous.thread_id == update.thread_id
        {
            **last = notification.into_owned();
            return;
        }

        if let ServerNotification::AgentMessageDelta(delta) = notification.as_ref()
            && delta.delta.len() > MAX_BUFFERED_AGENT_MESSAGE_DELTA_BYTES
        {
            self.buffer_truncated = true;
            self.live_starts = None;
            return;
        }

        if let ServerNotification::AgentMessageDelta(delta) = notification.as_ref()
            && self.attachment_prefix != Some(self.buffer.len())
            && let Some(ThreadBufferedEvent::Notification(previous)) = self.buffer.back_mut()
            && let ServerNotification::AgentMessageDelta(previous) = previous.as_mut()
            && previous.thread_id == delta.thread_id
            && previous.turn_id == delta.turn_id
            && previous.item_id == delta.item_id
            && previous.delta.len().saturating_add(delta.delta.len())
                <= MAX_COALESCED_AGENT_MESSAGE_DELTA_BYTES
        {
            previous.delta.push_str(&delta.delta);
            self.buffered_agent_message_delta_bytes = self
                .buffered_agent_message_delta_bytes
                .saturating_add(delta.delta.len());
            self.evict_overflowing_events();
            return;
        }

        self.push_buffered_event(ThreadBufferedEvent::Notification(Box::new(
            notification.into_owned(),
        )));
    }

    pub(super) fn push_buffered_event(&mut self, event: ThreadBufferedEvent) {
        if let ThreadBufferedEvent::Notification(notification) = &event
            && let ServerNotification::AgentMessageDelta(delta) = notification.as_ref()
        {
            self.buffered_agent_message_delta_bytes = self
                .buffered_agent_message_delta_bytes
                .saturating_add(delta.delta.len());
        }
        // Also reconcile notifications buffered while resume was fetching history.
        if let ThreadBufferedEvent::Notification(notification) = &event
            && let ServerNotification::ThreadStatusChanged(status) = notification.as_ref()
            && status.status == codex_app_server_protocol::ThreadStatus::Idle
            && self.turns.last().is_some_and(|turn| {
                turn.status == codex_app_server_protocol::TurnStatus::InProgress
                    && self.active_turn_id() == Some(turn.id.as_str())
            })
        {
            self.clear_active_turn_id();
        }
        self.buffer.push_back(event);
        self.evict_overflowing_events();
    }

    fn evict_overflowing_events(&mut self) {
        while self.buffer.len() > self.capacity
            || self.buffered_agent_message_delta_bytes > MAX_BUFFERED_AGENT_MESSAGE_DELTA_BYTES
        {
            // History pressure must not dismiss a live prompt. Keep the hard cap
            // even if the buffer contains nothing but unanswered requests.
            let index = self.pending_interactive_replay.eviction_index(&self.buffer);
            let Some(removed) = self.buffer.remove(index) else {
                break;
            };
            if let Some(prefix) = &mut self.attachment_prefix
                && index < *prefix
            {
                *prefix -= 1;
            }
            match removed {
                ThreadBufferedEvent::Notification(notification) => {
                    self.buffer_truncated = true;
                    if let ServerNotification::AgentMessageDelta(delta) = notification.as_ref() {
                        self.buffered_agent_message_delta_bytes = self
                            .buffered_agent_message_delta_bytes
                            .saturating_sub(delta.delta.len());
                    } else if let ServerNotification::TurnStarted(started) = *notification
                        && self.active_turn_id() == Some(&started.turn.id)
                    {
                        self.evicted_active_turn = Some(Box::new(started.turn));
                    }
                }
                ThreadBufferedEvent::InterruptFailure(_) => self.buffer_truncated = true,
                ThreadBufferedEvent::Request(request) => self
                    .pending_interactive_replay
                    .note_evicted_server_request(request.as_ref()),
                ThreadBufferedEvent::HistoryEntryResponse(_)
                | ThreadBufferedEvent::FeedbackSubmission(_) => {}
            }
            if self.buffer_truncated {
                self.live_starts = None;
            }
        }
    }
}

#[cfg(test)]
#[path = "thread_event_buffer_tests.rs"]
mod tests;
