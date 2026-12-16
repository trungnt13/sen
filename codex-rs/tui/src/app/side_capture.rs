//! A cold side switch retires the editor before its app mailbox is drained.
//! Keep its presentation addressable until the capture reaches the front of the
//! mailbox. Pending history edits and older pages then land on the same view.

use super::thread_views::ThreadView;
use super::*;
use crate::backend_id::ThreadKey;
use crate::backend_id::ThreadViewId;
use std::ops::Deref;
use std::ops::DerefMut;

/// Voice keeps its editor past the capture boundary.
pub(super) struct BackgroundVoice(Box<ThreadView>);

impl Deref for BackgroundVoice {
    type Target = ChatWidget;

    fn deref(&self) -> &ChatWidget {
        &self.0.chat_widget
    }
}

impl DerefMut for BackgroundVoice {
    fn deref_mut(&mut self) -> &mut ChatWidget {
        &mut self.0.chat_widget
    }
}

#[cfg(test)]
impl From<ChatWidget> for BackgroundVoice {
    fn from(widget: ChatWidget) -> Self {
        Self(Box::new(ThreadView::new(widget)))
    }
}

impl ThreadViews {
    pub(super) fn get_including_voice_mut<'a>(
        &'a mut self,
        key: ThreadKey,
        voice: &'a mut Option<BackgroundVoice>,
    ) -> Option<&'a mut ThreadView> {
        self.get_mut(key).or_else(|| {
            voice
                .as_mut()
                .filter(|v| v.view_id().parked_key() == Some(key))
                .map(|v| v.0.as_mut())
        })
    }

    pub(super) fn keep_pending_voice_capture(&mut self, voice: BackgroundVoice) {
        if let Some(key) = voice.view_id().parked_key()
            && self.get_mut(key).is_none()
        {
            self.insert(key, *voice.0);
        }
    }
}

impl App {
    pub(super) async fn queue_side_capture(&mut self, pair: ThreadId, id: ThreadId) {
        let generation = match self.threads.thread_event_channels.get(&id) {
            Some(channel) if channel.pending_events.is_empty() => {
                let store = channel.store.lock().await;
                match store.idle_replay_blocker() {
                    Some(reason) => Err(reason),
                    None => Ok(store.transcript_generation),
                }
            }
            Some(_) => Err("unhandled_thread_events"),
            None => Err("missing_store"),
        };
        if let Err(reason) = generation {
            tracing::debug!(target: "codex_tui::app::session_lifecycle", thread_id = %id, reason, "parked transcript capture declined");
        }
        let captured_generation = generation.ok();
        let key = self.thread_view_key(id);
        self.chat_widget.park_view(key);
        let owner = self.chat_widget.view_id().clone();
        self.app_event_tx.send(AppEvent::ParkSideCompanion {
            pair,
            owner,
            captured_generation,
        });
    }

    pub(super) fn retire_widget(&mut self, widget: ChatWidget) {
        let key = widget.view_id().parked_key();
        if key.is_none() && !widget.realtime_conversation_is_running() {
            return;
        }
        let mut view = ThreadView::new(widget);
        if key.is_some() {
            view.transcript_cells = std::mem::take(&mut self.transcript_cells);
            view.transcript_view = std::mem::take(&mut self.transcript_view);
            view.backtrack = std::mem::take(&mut self.backtrack);
            view.scrollback_has_older_history = self.scrollback_has_older_history;
        }
        if view.chat_widget.realtime_conversation_is_running() {
            view.chat_widget.park_voice();
            self.background_voice = Some(BackgroundVoice(Box::new(view)));
        } else if let Some(key) = key {
            self.thread_views.insert(key, view);
        }
    }

    pub(super) async fn finish_side_capture(
        &mut self,
        pair: ThreadId,
        owner: ThreadViewId,
        captured_generation: Option<u64>,
    ) {
        let Some(key) = owner.parked_key() else {
            return;
        };
        if self.thread_views.current_key() == Some(key) {
            return;
        }
        let Some(view) = self
            .thread_views
            .get_including_voice_mut(key, &mut self.background_voice)
            .filter(|view| view.chat_widget.view_id() == &owner)
        else {
            return;
        };
        if self.threads.side_threads.contains_key(&pair)
            || self
                .threads
                .sidebars
                .get(&self.primary_thread_id)
                .is_some_and(|pane| pane.agents.detail == Some(pair))
        {
            let mut pane = SideCompanion::capture(view);
            if let Some(generation) = captured_generation {
                let state = pane
                    .ensure_idle_transcript()
                    .and_then(|()| view.chat_widget.take_parked_replay_state());
                match state {
                    Ok(state) => pane.replay_state = Some((generation, state)),
                    Err(reason) => {
                        tracing::debug!(target: "codex_tui::app::session_lifecycle", thread_id = %key.thread_id, reason, "parked transcript capture declined")
                    }
                }
            }
            self.threads.side_companions.insert(key.thread_id, pane);
        } else if let Some(origin) = self
            .threads
            .sidebars
            .get_mut(&self.primary_thread_id)
            .and_then(|pane| {
                pane.link_history
                    .iter_mut()
                    .rev()
                    .find(|origin| origin.agent == Some(pair))
            })
        {
            origin.reader = Some(Box::new(SideCompanion::capture(view)));
        }
        owner.set_parked_key(/*key*/ None);
        self.thread_views.remove(key);
        self.compact_idle_history(key.thread_id).await;
    }
}
