//! A saved-child subscription is prepared on its originating connection. Only the
//! latest chooser intent may install it. Release is serialized with reopening that child.

use super::thread_attachment;
use super::thread_attachment::CloseState;
use super::thread_attachment::Incoming;
use super::thread_attachment::Prepared;
use super::*;
use crate::app_server_session::SideChatStorage;
use crate::backend_id::BackendId;
use crate::bottom_pane::TranscriptFocus;
use crate::bottom_pane::TranscriptFooter;
use crate::footer_hint::Hint;
use crate::footer_hint::HintFocus;
use crate::sidebar_chooser::Discovery;
use crate::sidebar_chooser::OpenState;
use crate::sidebar_chooser::Opening;
use ratatui::style::Styled;
use uuid::Uuid;

pub(crate) use super::thread_attachment::Target;

struct Flight {
    request: Uuid,
    started: Instant,
    retired: bool,
    // None while releasing an unclaimed subscription.
    incoming: Option<Incoming>,
}

pub(super) struct Openings {
    active: HashMap<(BackendId, ThreadId), Flight>,
    pub(super) agent: Option<super::agent_switch::Switch>,
    held: Option<Box<(Uuid, AppEvent)>>,
    // Background completions survive app event channel rotation on reconnect.
    pub(super) tx: AppEventSender,
    completions: mpsc::UnboundedReceiver<AppEvent>,
}

impl Default for Openings {
    fn default() -> Self {
        let (tx, completions) = mpsc::unbounded_channel();
        Self {
            active: HashMap::new(),
            agent: None,
            held: None,
            tx: AppEventSender::new(tx),
            completions,
        }
    }
}

impl Openings {
    pub(super) fn busy(&self, target: crate::backend_id::ThreadKey) -> bool {
        self.active
            .contains_key(&(target.backend_id, target.thread_id))
    }

    pub(super) fn releasing(&self, target: Target, request: Uuid) -> bool {
        self.active.get(&target.key()).is_some_and(|flight| {
            flight.request == request && !flight.retired && flight.incoming.is_none()
        })
    }

    pub(super) fn can_start(&self, target: Target) -> bool {
        !self.busy(target.backend_id.thread(target.child)) && self.active.len() < 2
    }

    pub(super) fn start(&mut self, target: Target, request: Uuid, incoming: Incoming) -> Instant {
        let started = Instant::now();
        self.active.insert(
            target.key(),
            Flight {
                request,
                started,
                retired: false,
                incoming: Some(incoming),
            },
        );
        started
    }

    pub(super) async fn next_event(
        &mut self,
        events: &mut mpsc::UnboundedReceiver<AppEvent>,
    ) -> Option<AppEvent> {
        // A fast read or reconnect can beat mouse-up. Keep the gesture on the
        // source side of the input drain. The outer loop polls us again after
        // each input; keep ownership here so cancellation still retires the
        // subscription through normal dispatch. Bound a lost release.
        let waiting = self.agent.as_ref().and_then(|intent| {
            let click = intent.click.as_ref()?;
            let deadline = click.pressed_at + Duration::from_secs(/*secs*/ 2);
            if click.release.is_some() || Instant::now() >= deadline {
                return None;
            }
            // Reselecting a disconnected agent can reuse the canceled
            // restore. Only finish_saved_chat can authorize that handoff.
            let request = intent.request.or_else(|| {
                self.active
                    .get(&intent.target.key())
                    .filter(|flight| !flight.retired && flight.incoming.is_some())
                    .map(|flight| flight.request)
            })?;
            Some((request, deadline))
        });
        loop {
            if let Some(held) = &self.held {
                if let Some((request, deadline)) = waiting
                    && held.0 == request
                {
                    tokio::select! {
                        event = events.recv() => return event,
                        event = self.completions.recv() => return event,
                        () = tokio::time::sleep_until(deadline.into()) => {}
                    }
                }
                return self.held.take().map(|held| held.1);
            }
            let event = tokio::select! {
                event = events.recv() => return event,
                event = self.completions.recv() => event?,
            };
            if let Some((pending, _)) = waiting
                && matches!(&event, AppEvent::AgentSwitchPrepared { request, .. }
                    | AppEvent::SavedChatPrepared { request, .. } if *request == pending)
            {
                self.held = Some(Box::new((pending, event)));
            } else {
                return Some(event);
            }
        }
    }

    pub(super) fn preparing(&self, child: ThreadId, channel: Option<&ThreadEventChannel>) -> bool {
        channel.is_some_and(|channel| {
            channel
                .backend_id
                .and_then(|owner| self.active.get(&(owner, child)))
                .and_then(|flight| flight.incoming.as_ref())
                .is_some_and(|incoming| incoming.uses_channel(channel))
        })
    }

    /// A new buffer defaults to Live before its resume completes. An existing
    /// live channel still owns its subscription while we fill a history gap.
    pub(super) fn created_channel(
        &self,
        key: crate::backend_id::ThreadKey,
        channel: &ThreadEventChannel,
    ) -> bool {
        self.active
            .get(&(key.backend_id, key.thread_id))
            .and_then(|flight| flight.incoming.as_ref())
            .is_some_and(|incoming| incoming.created_channel && incoming.uses_channel(channel))
    }

    pub(super) fn abandon(&mut self) {
        for flight in self.active.values_mut() {
            flight.retired = true;
        }
    }

    /// A provisional close is applied only after checking which runtime the resume attached.
    pub(super) fn observe(
        &mut self,
        owner: BackendId,
        child: ThreadId,
        channel: Option<&ThreadEventChannel>,
        notification: &ServerNotification,
    ) -> bool {
        if let Some(intent) = &mut self.agent {
            intent.observe(owner, child, notification);
        }
        let Some(updates) = self
            .active
            .get_mut(&(owner, child))
            .filter(|flight| !flight.retired)
            .and_then(|flight| flight.incoming.as_mut())
            .filter(|incoming| incoming.owns_channel(channel, owner))
        else {
            return false;
        };
        let updates = &mut updates.received;
        match notification {
            ServerNotification::ThreadNameUpdated(n) => {
                updates.name = Some(n.thread_name.clone());
            }
            ServerNotification::ThreadSettingsUpdated(n) => {
                updates.settings = Some(n.thread_settings.clone())
            }
            ServerNotification::ThreadReadStateChanged(_) => updates.read_state_changed = true,
            ServerNotification::TurnStarted(_) | ServerNotification::TurnCompleted(_) => {
                updates.turn_changed = true
            }
            ServerNotification::ThreadClosed(_) => {
                updates.close = CloseState::Reported;
                return true;
            }
            ServerNotification::ThreadStarted(_) => updates.close = CloseState::Open,
            _ => {}
        }
        false
    }
}

impl App {
    pub(super) fn can_cycle_scrollback_chats(&self) -> bool {
        self.scrollback_side_chats_enabled()
            && self.overlay.is_none()
            && self.chat_widget.completion_can_yield_focus()
            && self.sidebar_chooser_available()
    }

    pub(super) fn scrollback_cycle_pending(&self) -> bool {
        self.can_cycle_scrollback_chats()
            && self.sidebar().is_some_and(|pane| {
                matches!(pane.discovery, Discovery::Loading { cycle: true, .. })
                    || pane
                        .opening
                        .as_ref()
                        .is_some_and(|opening| opening.scrollback_origin.is_some())
            })
    }

    pub(super) fn scrollback_cycle_footer(&self, width: u16) -> Option<TranscriptFooter> {
        self.scrollback_cycle_pending().then(|| {
            let status = "Switching chats…".set_style(crate::style::secondary_text_style());
            let esc = crate::key_hint::plain(KeyCode::Esc).display_label();
            let hints = [Hint::Status(status.into()), Hint::key(esc, "to cancel")];
            let width = crate::bottom_pane::inset_footer_hint_area(Rect {
                width,
                ..Rect::default()
            })
            .width;
            TranscriptFooter {
                text: HintFocus::Active
                    .render_lines(hints, width, /*max_rows*/ 2)
                    .into(),
                focus: TranscriptFocus::Keyboard,
                cursor_column: None,
            }
        })
    }

    pub(super) fn waiting_saved_chat(&self) -> Option<Target> {
        let opening = self.sidebar()?.opening.as_ref()?;
        matches!(opening.state, OpenState::Waiting).then_some(opening.target)
    }

    pub(super) fn wants_saved_chat(&self, target: Target) -> bool {
        let Some(opening) = self.sidebar().and_then(|pane| pane.opening.as_ref()) else {
            return false;
        };
        if opening.target != target
            || self
                .app_server_backend_id
                .is_some_and(|id| id != target.backend_id)
            || matches!(opening.state, OpenState::Failed(_))
        {
            return false;
        }
        let active = self.current_displayed_thread_id();
        match opening.scrollback_origin {
            Some(origin) => active == Some(origin) && self.can_cycle_scrollback_chats(),
            None => {
                !self.reconnect.offline
                    && active == Some(target.parent)
                    && self.chooser_focus() == Some(sidebar::PaneFocus::Sidebar)
            }
        }
    }

    pub(super) async fn open_saved_chat(
        &mut self,
        tui: &mut tui::Tui,
        server: &mut AppServerSession,
        target: Target,
    ) -> Result<()> {
        if !self.can_select_thread()
            || (self.scrollback_side_chats_enabled()
                && (self.overlay.is_some() || !self.sidebar_chooser_available()))
        {
            return Ok(());
        }
        let pane = self.sidebar_mut();
        pane.agents.pending_link = None;
        pane.focus_document_request = None;
        let child = target.child;
        if self
            .sidebar()
            .and_then(|pane| pane.closing_chats.get(&child))
            .is_some_and(|task| !task.is_finished())
            || self
                .threads
                .side_threads
                .get(&child)
                .is_some_and(|side| side.close_request.is_some())
        {
            self.chat_widget.add_info_message(
                "Side chat is still closing. Try again in a moment.".to_string(),
                /*hint*/ None,
            );
            return Ok(());
        }
        if self
            .threads
            .side_threads
            .get(&child)
            .is_some_and(|side| side.storage == SideChatStorage::Temporary)
        {
            return self.select_agent_thread(tui, server, child).await;
        }
        let scrollback_origin = self
            .current_displayed_thread_id()
            .filter(|_| self.scrollback_side_chats_enabled());
        let flight = self.saved_openings.active.get(&target.key());
        let state = if let Some(flight) = flight
            && flight.incoming.is_some()
            && !flight.retired
        {
            OpenState::Loading(flight.started)
        } else if !self.saved_openings.can_start(target) {
            OpenState::Waiting
        } else {
            let side = side::SideThreadState {
                storage: SideChatStorage::Attached,
                ..side::SideThreadState::new(target.parent)
            };
            self.threads.abandoned_side_threads.remove(&child);
            if let Some(channel) = self.threads.thread_event_channels.get(&child)
                && channel.backend_id.is_none_or(|id| id == target.backend_id)
                && (channel.archived || !self.should_attach_live_thread_for_selection(child))
                && channel.store.lock().await.session.is_some()
            {
                self.threads.side_threads.entry(child).or_insert(side);
                return self.select_agent_thread(tui, server, child).await;
            }
            let request = Uuid::new_v4();
            let incoming = Incoming::begin(self, server, target).await;
            let started = self.saved_openings.start(target, request, incoming);
            let view = server.attachment_view(child);
            let config = self.config.clone();
            let settings = self.local_settings.clone();
            let tx = self.saved_openings.tx.clone();
            tokio::spawn(async move {
                let prepared =
                    thread_attachment::prepare_saved(view, &settings, &config, child).await;
                tx.send(AppEvent::SavedChatPrepared {
                    target,
                    request,
                    result: Box::new(prepared),
                });
            });
            OpenState::Loading(started)
        };
        self.sidebar_mut().opening = Some(Opening {
            target,
            scrollback_origin,
            state,
        });
        tui.frame_requester().schedule_frame();
        Ok(())
    }

    pub(super) async fn finish_saved_chat(
        &mut self,
        tui: &mut tui::Tui,
        server: &mut AppServerSession,
        target: Target,
        request: Uuid,
        mut prepared: Prepared,
    ) -> Result<()> {
        let child = target.child;
        // A fresh selection of the same disconnected agent can use the pending restore.
        // Never join an old connection's flight or transfer its canceled typeahead.
        let reselected = prepared.agent_read.is_some()
            && self.wants_agent(tui, target, /*request*/ None)
            && self
                .threads
                .thread_event_channels
                .get(&child)
                .is_some_and(|channel| {
                    channel.attachment() == ThreadEventAttachment::DisconnectedAgent
                });
        let wants = server.backend_id() == target.backend_id
            && if prepared.agent_read.is_some() {
                (reselected || self.wants_agent(tui, target, Some(request)))
                    && self.can_select_thread()
            } else {
                self.wants_saved_chat(target)
                    && (self.scrollback_side_chats_enabled()
                        || self.conversation_focus_available(tui))
                    && self.sidebar_chooser_available()
                    && self.can_select_thread()
            };
        let Some(flight) = self
            .saved_openings
            .active
            .get_mut(&target.key())
            .filter(|f| f.request == request)
        else {
            return Ok(());
        };
        let Some(mut incoming) = flight.incoming.take() else {
            return Ok(());
        };
        let channel = self.threads.thread_event_channels.get(&child);
        let owned = !flight.retired && incoming.owns_channel(channel, target.backend_id);
        // Esc cancels focus, not a previously visited agent's subscription. Keep the
        // restored stream and its requests only on the same connection and channel.
        let restoring = owned
            && prepared.agent_read.is_some()
            && server.backend_id() == target.backend_id
            && self.primary_thread_id == Some(target.parent)
            && self.threads.agent_navigation.is_visible(child)
            && !self.threads.overview.blocks_open(&child)
            && !self.threads.side_threads.contains_key(&child)
            && channel.is_some_and(|channel| {
                channel.attachment() == ThreadEventAttachment::DisconnectedAgent
            });
        let current = wants
            && owned
            && (prepared.agent_read.is_none() || incoming.created_channel || restoring);
        if (current || restoring)
            && incoming.received.close == CloseState::Reported
            && matches!(
                prepared.result,
                Ok(thread_attachment::PreparedAttachment::Live(_))
            )
        {
            incoming.received.close = CloseState::Checking;
            flight.incoming = Some(incoming);
            let mut view = server.request_view();
            let tx = self.saved_openings.tx.clone();
            tokio::spawn(async move {
                prepared.close_check = match view.thread_read(child, /*include_turns*/ false).await
                {
                    Ok(thread) => {
                        Ok(thread.status == codex_app_server_protocol::ThreadStatus::NotLoaded)
                    }
                    Err(err) if App::is_terminal_thread_read_error(&err) => Ok(true),
                    Err(err) => Err(err.to_string()),
                };
                tx.send(AppEvent::SavedChatPrepared {
                    target,
                    request,
                    result: Box::new(prepared),
                });
            });
            return Ok(());
        }
        if incoming.received.close == CloseState::Checking {
            match prepared.close_check {
                Ok(true) => incoming.received.close = CloseState::Closed,
                Ok(false) => incoming.received.close = CloseState::Open,
                Err(error) => prepared.result = Err(error),
            }
        }
        let agent = prepared.agent_read.is_some();
        let mut replay_cached = None;
        if let Some(read) = prepared.agent_read {
            let intent = if self
                .saved_openings
                .agent
                .as_ref()
                .is_some_and(|s| s.request == Some(request) || (restoring && reselected))
            {
                self.take_agent_switch()
            } else {
                None
            }
            .filter(|_| current);
            if intent.is_some() || restoring {
                if !restoring
                    && read
                        .as_ref()
                        .as_ref()
                        .is_err_and(Self::is_terminal_thread_read_error)
                {
                    self.threads.agent_navigation.remove(child);
                    // Skip a vanished reader on the next Back. Transient errors
                    // and cancellation keep the return point for retry.
                    if matches!(
                        intent.as_ref().map(|s| s.destination),
                        Some(super::agent_switch::Destination::PreviousReader(_))
                    ) {
                        self.sidebar_mut().pop_reader_origin(child);
                    }
                } else {
                    self.apply_agent_liveness(child, *read);
                }
                match prepared.result {
                    Ok(attachment) => {
                        self.finish_saved_release(target, request);
                        server.install_attachment_metadata(
                            child,
                            prepared.metadata,
                            incoming.received.read_state_changed,
                        );
                        return Box::pin(self.install_agent(
                            tui,
                            server,
                            child,
                            attachment,
                            &incoming.received,
                            intent,
                        ))
                        .await;
                    }
                    Err(_) if restoring => {
                        replay_cached = intent.map(|pending| pending.destination)
                    }
                    Err(ref message) => self.add_agents_overview_error(message.clone()),
                }
            }
        } else if current && let Ok(attachment) = prepared.result {
            self.finish_saved_release(target, request);
            return self
                .install_saved_chat(
                    tui,
                    server,
                    target,
                    attachment,
                    prepared.metadata,
                    &incoming.received,
                )
                .await;
        }
        let release = incoming
            .discard(self, target, prepared.metadata.subscribed)
            .await;
        if !agent
            && let Some(pane) = self.threads.sidebars.get_mut(&Some(target.parent))
            && let Some(opening) = pane.opening.take_if(|opening| {
                opening.target == target && matches!(opening.state, OpenState::Loading(_))
            })
            && current
            && let Err(message) = prepared.result
        {
            if opening.scrollback_origin.is_some() {
                self.chat_widget
                    .add_error_message(format!("Failed to open side chat: {message}"));
            } else {
                pane.opening = Some(Opening {
                    state: OpenState::Failed(message),
                    ..opening
                });
            }
        }
        if let Some(release) = release {
            let tx = self.saved_openings.tx.clone();
            tokio::spawn(async move {
                let result = release.await;
                if let Err(error) = &result {
                    tracing::warn!(%child, %error, "failed to release saved chat subscription");
                }
                tx.send(AppEvent::SavedChatReleased {
                    target,
                    request,
                    unsubscribed: result.is_ok(),
                });
            });
        } else {
            self.finish_saved_release(target, request);
        }
        if let Some(destination) = replay_cached {
            // Failed hydration can still have subscribed. Fence its release above but
            // keep the same read-only transcript available as a synchronous retry.
            return Box::pin(destination.select(
                self,
                tui,
                server,
                child,
                super::agent_switch::Ready::Prepared(thread_attachment::Selection {
                    mode: thread_attachment::SelectionMode::ReplayOnly,
                    source: thread_attachment::SelectionSource::Cached,
                }),
            ))
            .await;
        }
        tui.frame_requester().schedule_frame();
        Ok(())
    }

    pub(super) fn finish_saved_release(&mut self, target: Target, request: Uuid) {
        if self
            .saved_openings
            .active
            .get(&target.key())
            .is_some_and(|flight| flight.request == request)
        {
            self.saved_openings.active.remove(&target.key());
            if self.waiting_saved_chat().is_some()
                || self
                    .saved_openings
                    .agent
                    .as_ref()
                    .is_some_and(|s| s.request.is_none())
            {
                self.saved_openings.tx.send(AppEvent::StartQueuedSavedChat);
            }
        }
    }
}
