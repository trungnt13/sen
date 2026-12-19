//! Prepare a picker selection without handing its keystrokes to the source.
//! A provisional subscription uses the same event buffer and release fence as a saved chat.
use super::thread_attachment;
use super::thread_attachment::ChannelMode;
use super::thread_attachment::Incoming;
use super::thread_attachment::Prepared;
use super::thread_attachment::PreparedAttachment;
use super::thread_attachment::Selection;
use super::thread_attachment::SelectionMode;
use super::thread_attachment::Target;
use super::*;
use crate::app_server_session::ResumeModelSettings;
use crate::backend_id::ThreadViewId;
use codex_app_server_protocol::ThreadReadResponse;
use std::ops::ControlFlow;
use tokio_util::task::AbortOnDropHandle;
use uuid::Uuid;

pub(super) struct Switch {
    pub(super) target: Target,
    pub(super) request: Option<Uuid>,
    source: ThreadViewId,
    draft: String,
    pasted: bool,
    warm: Option<WarmRead>,
}

// A metadata request owns no subscription. Cancellation must leave the existing
// event stream and any approvals on it intact.
struct WarmRead {
    store: std::sync::Weak<Mutex<ThreadEventStore>>,
    _task: AbortOnDropHandle<()>,
    stale: bool,
}

impl Switch {
    pub(super) fn observe(
        &mut self,
        owner: crate::backend_id::BackendId,
        id: ThreadId,
        notification: &ServerNotification,
    ) {
        if self.target.key() == (owner, id)
            && let Some(read) = &mut self.warm
            && matches!(
                notification,
                ServerNotification::ThreadClosed(_)
                    | ServerNotification::ThreadStarted(_)
                    | ServerNotification::ThreadStatusChanged(
                        codex_app_server_protocol::ThreadStatusChangedNotification {
                            status: codex_app_server_protocol::ThreadStatus::NotLoaded,
                            ..
                        }
                    )
                    | ServerNotification::ThreadSettingsUpdated(_)
                    | ServerNotification::ThreadReadStateChanged(_)
                    | ServerNotification::TurnStarted(_)
                    | ServerNotification::TurnCompleted(_)
            )
        {
            read.stale = true;
        }
    }
}

impl AgentNavigationDirection {
    pub(super) fn from_key(key: KeyEvent, allow_word_motion_fallback: bool) -> Option<Self> {
        if previous_agent_shortcut_matches(key, allow_word_motion_fallback) {
            Some(Self::Previous)
        } else if next_agent_shortcut_matches(key, allow_word_motion_fallback) {
            Some(Self::Next)
        } else {
            None
        }
    }
}

impl App {
    pub(super) async fn pick_agent(
        &mut self,
        tui: &mut tui::Tui,
        server: &mut AppServerSession,
        child: ThreadId,
    ) -> Result<()> {
        self.take_agent_switch();
        let Some(parent) = self.primary_thread_id else {
            return self.select_agent_thread(tui, server, child).await;
        };
        let target = Target {
            parent,
            child,
            backend_id: server.backend_id(),
        };
        let cached = self.threads.thread_event_channels.contains_key(&child)
            && !self.saved_openings.busy(target.backend_id.thread(child));
        if (child == parent && (!cached || self.active_side_parent_thread_id() == Some(parent)))
            || self.current_displayed_thread_id() == Some(child)
            || (cached
                && (self.should_attach_live_thread_for_selection(child)
                    || !self.threads.agent_navigation.is_visible(child)))
            || self.threads.side_threads.contains_key(&child)
            || self.chat_widget.has_active_view()
            || self.reconnect.offline
            || self
                .check_thread_owner(server.backend_id().thread(child))
                .is_err()
        {
            return self.select_agent_thread(tui, server, child).await;
        }
        if self.threads.overview.blocks_open(&child) || !self.can_select_thread() {
            return Ok(());
        }
        if let Some(pane) = self.threads.sidebars.get_mut(&self.sidebar_parent()) {
            pane.agents.pending_link = None;
        }
        self.saved_openings.agent = Some(Switch {
            target,
            request: None,
            pasted: false,
            warm: None,
            source: self.chat_widget.view_id().clone(),
            draft: String::new(),
        });
        self.cancel_pending_key_chord();
        self.chat_widget.set_footer_hint_override(Some(vec![(
            "Switching chats…".into(),
            "esc to cancel".into(),
        )]));
        if cached {
            self.start_warm_read(server, child);
        } else {
            self.start_waiting_agent(server).await;
        }
        tui.frame_requester().schedule_frame();
        Ok(())
    }

    fn start_warm_read(&mut self, server: &mut AppServerSession, child: ThreadId) {
        let request = Uuid::new_v4();
        let store = Arc::downgrade(&self.threads.thread_event_channels[&child].store);
        let tx = self.saved_openings.tx.clone();
        let read = server.read_thread_metadata(child);
        let task = tokio::spawn(async move {
            tx.send(AppEvent::AgentMetadataRead {
                request,
                result: Box::new(read.await),
            });
        });
        let intent = self
            .saved_openings
            .agent
            .as_mut()
            .expect("pending selection");
        intent.request = Some(request);
        intent.warm = Some(WarmRead {
            store,
            _task: AbortOnDropHandle::new(task),
            stale: false,
        });
    }

    pub(super) async fn finish_warm_switch(
        &mut self,
        tui: &mut tui::Tui,
        server: &mut AppServerSession,
        request: Uuid,
        result: Result<ThreadReadResponse>,
    ) -> Result<()> {
        let Some(intent) = self
            .saved_openings
            .agent
            .as_ref()
            .filter(|s| s.request == Some(request))
        else {
            return Ok(());
        };
        let target = intent.target;
        let child = target.child;
        let Some(read) = &intent.warm else {
            return Ok(());
        };
        let stale = read.stale;
        if server.backend_id() != target.backend_id
            || !self.wants_agent(target, Some(request))
            || self.saved_openings.busy(target.backend_id.thread(child))
            || !self
                .threads
                .thread_event_channels
                .get(&child)
                .is_some_and(|channel| {
                    read.store.ptr_eq(&Arc::downgrade(&channel.store))
                        && !channel.archived
                        && channel.attachment() == ThreadEventAttachment::Live
                })
            || !self.can_select_thread()
        {
            self.take_agent_switch();
            return Ok(());
        }
        // Do not overwrite a newer close, receipt or turn boundary with a delayed read.
        if stale {
            self.start_warm_read(server, child);
            return Ok(());
        }
        let Some(pending) = self.take_agent_switch() else {
            return Ok(());
        };
        let settings = if result.is_ok() {
            ResumeModelSettings::PreserveAfterRead
        } else {
            ResumeModelSettings::PreserveExistingThread
        };
        let thread = result.map(|response| {
            server.remember_read_state(child, response.read_state);
            response.thread
        });
        if self.apply_agent_liveness(child, thread) {
            self.select_after_liveness(tui, server, child, settings)
                .await?;
            self.apply_switch_draft(child, pending);
        }
        Ok(())
    }

    pub(super) fn wants_agent(&self, target: Target, request: Option<Uuid>) -> bool {
        self.saved_openings.agent.as_ref().is_some_and(|intent| {
            intent.target == target
                && intent.request == request
                && &intent.source == self.chat_widget.view_id()
        }) && !self.reconnect.offline
            && self.primary_thread_id == Some(target.parent)
            && self
                .check_thread_owner(target.backend_id.thread(target.child))
                .is_ok()
            && !self.threads.overview.blocks_open(&target.child)
            && !self.threads.side_threads.contains_key(&target.child)
            && self.threads.agent_navigation.is_visible(target.child)
            && !self.chat_widget.has_misalignment_policy_violation()
            && !self.chat_widget.has_active_view()
            && !self.chat_widget.has_pending_protected_request()
            && self.overlay.is_none()
    }

    pub(super) async fn start_waiting_agent(&mut self, server: &mut AppServerSession) {
        let Some(intent) = self
            .saved_openings
            .agent
            .as_ref()
            .filter(|s| s.request.is_none())
        else {
            return;
        };
        let target = intent.target;
        let child = target.child;
        if !self.saved_openings.can_start(target) {
            return;
        }
        if target.backend_id != server.backend_id()
            || !self.wants_agent(target, /*request*/ None)
            || self.threads.thread_event_channels.contains_key(&child)
            || !self.can_select_thread()
        {
            self.take_agent_switch();
            return;
        }
        let request = Uuid::new_v4();
        if let Some(intent) = &mut self.saved_openings.agent {
            intent.request = Some(request);
        }
        let incoming = Incoming::begin(self, server, target).await;
        self.saved_openings.start(target, request, incoming);
        let mut view = server.attachment_view(child);
        let config = self.config.clone();
        let settings = self.local_settings.clone();
        let tx = self.saved_openings.tx.clone();
        tokio::spawn(async move {
            let read = view.thread_read(child, /*include_turns*/ false).await;
            let result = if read.as_ref().is_err_and(App::is_terminal_thread_read_error) {
                Err(format!("Agent thread {child} is no longer available."))
            } else {
                let mode = if read.is_ok() {
                    ResumeModelSettings::PreserveAfterRead
                } else {
                    ResumeModelSettings::PreserveExistingThread
                };
                thread_attachment::prepare(&mut view, &settings, &config, child, mode)
                    .await
                    .map_err(|err| format!("Failed to attach to agent thread {child}: {err}"))
            };
            tx.send(AppEvent::SavedChatPrepared {
                target,
                request,
                result: Box::new(Prepared {
                    result,
                    metadata: view.take_attachment_metadata(child),
                    close_check: Ok(false),
                    agent_read: Some(Box::new(read)),
                }),
            });
        });
    }

    pub(super) fn take_agent_switch(&mut self) -> Option<Switch> {
        let pending = self.saved_openings.agent.take()?;
        if &pending.source != self.chat_widget.view_id() {
            return None;
        }
        self.chat_widget.set_footer_hint_override(/*items*/ None);
        Some(pending)
    }

    pub(super) fn agent_switch_input(
        &mut self,
        event: &mut TuiEvent,
    ) -> ControlFlow<Option<ThreadId>> {
        if self.chat_widget.has_active_view()
            || self.chat_widget.has_pending_protected_request()
            || self.overlay.is_some()
        {
            self.take_agent_switch();
            return match event {
                TuiEvent::Key(_) | TuiEvent::Paste(_) | TuiEvent::Mouse(_) => {
                    ControlFlow::Break(None)
                }
                _ => ControlFlow::Continue(()),
            };
        }
        let Some(pending) = &mut self.saved_openings.agent else {
            return ControlFlow::Continue(());
        };
        if &pending.source != self.thread_views.current().chat_widget.view_id() {
            self.saved_openings.agent = None;
            return ControlFlow::Continue(());
        }
        // Never replay activation keys, shortcuts or pointer clicks into a different view.
        match event {
            TuiEvent::Key(key) if key.kind != KeyEventKind::Release => {
                if crate::key_hint::plain(KeyCode::Esc).is_press(*key)
                    || crate::key_hint::ctrl(KeyCode::Char('c')).is_press(*key)
                {
                    self.take_agent_switch();
                } else if pending.draft.is_empty()
                    && let Some(direction) =
                        AgentNavigationDirection::from_key(*key, !self.enhanced_keys_supported)
                {
                    let selected = self
                        .threads
                        .agent_navigation
                        .adjacent_thread_id(Some(pending.target.child), direction);
                    self.take_agent_switch();
                    return ControlFlow::Break(selected);
                } else if (key.modifiers - KeyModifiers::SHIFT).is_empty() {
                    match key.code {
                        KeyCode::Char(c) => pending.draft.push(c),
                        KeyCode::Backspace => {
                            pending.draft.pop();
                        }
                        _ => {}
                    }
                }
            }
            TuiEvent::Paste(text) => {
                pending.pasted = true;
                if pending.draft.is_empty() {
                    pending.draft = std::mem::take(text);
                } else {
                    pending.draft.push_str(text);
                }
            }
            TuiEvent::Key(_) | TuiEvent::Mouse(_) => {}
            _ => return ControlFlow::Continue(()),
        }
        ControlFlow::Break(None)
    }

    pub(super) async fn install_agent(
        &mut self,
        tui: &mut tui::Tui,
        server: &mut AppServerSession,
        child: ThreadId,
        prepared: PreparedAttachment,
        updates: &thread_attachment::SubscriptionUpdates,
        pending: Switch,
    ) -> Result<()> {
        let archived = matches!(
            &prepared,
            PreparedAttachment::ReplayOnly {
                read_only: Some(crate::chatwidget::ReadOnlyThread::Archived),
                ..
            }
        );
        let live = self
            .install_thread_attachment(server, child, prepared, ChannelMode::Reuse(updates))
            .await;
        let channel = self.ensure_thread_channel(child);
        channel.archived = archived;
        // The metadata read preceded hydration. A later turn boundary wins.
        let running = {
            let store = channel.store.lock().await;
            if store.active_turn_id().is_some() {
                Some(true)
            } else if updates.turn_changed || !store.turns.is_empty() || !live {
                Some(false)
            } else {
                None
            }
        };
        match running {
            Some(true) => self.threads.agent_navigation.mark_running(child),
            Some(false) => self.threads.agent_navigation.mark_stopped(child),
            None => {}
        }
        let mode = if live {
            SelectionMode::Live
        } else {
            SelectionMode::ReplayOnly
        };
        self.commit_thread_selection(
            tui,
            server,
            child,
            Selection {
                mode,
                source: thread_attachment::SelectionSource::Attached,
            },
        )
        .await?;
        if live {
            self.apply_switch_draft(child, pending);
        }
        Ok(())
    }

    fn apply_switch_draft(&mut self, child: ThreadId, pending: Switch) {
        if !pending.draft.is_empty()
            && !self.chat_widget.is_read_only_view()
            && !self.chat_widget.has_provider_error()
            && self.current_displayed_thread_id() == Some(child)
            && self.chat_widget.completion_can_yield_focus()
            && !self.chat_widget.has_pending_protected_request()
        {
            if pending.pasted {
                self.chat_widget.handle_paste(pending.draft);
            } else {
                self.chat_widget.insert_str(&pending.draft);
            }
        }
    }
}
