//! Prepare a picker selection without handing its keystrokes to the source.
//! A provisional subscription uses the same event buffer and release fence as a saved chat.
use super::agent_navigation::AgentPickerThreadVisibility;
use super::side_focus::ReaderFocus;
use super::sidebar::SidebarContent;
use super::sidebar_visibility::AgentOpening;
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
use crate::sidebar_tab_strip::SidebarTab;
use std::ops::ControlFlow;
use uuid::Uuid;

mod warm;

// Docking must bracket the final handoff, not the asynchronous preparation.
// Resume at the last verified step without repeating a read or a subscription.
pub(super) enum Ready {
    Select,
    AfterRead(ResumeModelSettings),
    Prepared(Selection),
}

impl Ready {
    pub(super) async fn select(
        self,
        app: &mut App,
        tui: &mut tui::Tui,
        server: &mut AppServerSession,
        child: ThreadId,
    ) -> Result<()> {
        match self {
            Self::Select => app.select_agent_thread(tui, server, child).await,
            Self::AfterRead(settings) => {
                app.select_after_liveness(tui, server, child, settings)
                    .await
            }
            Self::Prepared(selection) => {
                app.commit_thread_selection(tui, server, child, selection)
                    .await
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Destination {
    Conversation,
    Approval(Uuid),
    Chooser,
    Tab(SidebarContent),
    RestoreReader,
    // Focus an existing dock without replacing its link history.
    DockedReader,
    FocusSidebar,
    ReturnToChooser(ThreadId),
    CloseReader(ThreadId),
    CloseSide(ThreadId),
    PreviousReader(SidebarTab),
    ReaderParent(ThreadId, ReaderFocus),
    // A link may come from the passive transcript, not the focused widget.
    Link(ThreadId),
}

impl Destination {
    pub(super) fn is_reader_navigation(self) -> bool {
        matches!(
            self,
            Self::Approval(_)
                | Self::ReturnToChooser(_)
                | Self::ReaderParent(_, _)
                | Self::CloseReader(_)
                | Self::CloseSide(_)
                | Self::PreviousReader(_)
                | Self::Link(_)
                | Self::Tab(_)
                | Self::RestoreReader
                | Self::DockedReader
                | Self::FocusSidebar
        )
    }

    pub(super) async fn select(
        self,
        app: &mut App,
        tui: &mut tui::Tui,
        server: &mut AppServerSession,
        child: ThreadId,
        ready: Ready,
    ) -> Result<()> {
        match self {
            Self::Conversation => ready.select(app, tui, server, child).await,
            Self::Approval(_) => {
                let result = Box::pin(ready.select(app, tui, server, child)).await;
                if app.current_displayed_thread_id() == Some(child) {
                    app.chat_widget.protect_reader_handoff();
                }
                result
            }
            Self::ReturnToChooser(agent) => {
                // Keep both panes intact through replay, including failed selections.
                if let Err(error) = Box::pin(ready.select(app, tui, server, child)).await {
                    app.chat_widget.add_error_message(error.to_string());
                }
                app.finish_docked_return(child, agent);
                if app.current_displayed_thread_id() == Some(child) {
                    app.chat_widget.protect_reader_handoff();
                }
                tui.frame_requester().schedule_frame();
                Ok(())
            }
            Self::DockedReader | Self::FocusSidebar => {
                let parent = app.current_displayed_thread_id();
                let result = Box::pin(ready.select(app, tui, server, child)).await;
                if app.current_displayed_thread_id() == Some(child) {
                    app.chat_widget.protect_reader_handoff();
                    result?;
                    if self == Self::FocusSidebar {
                        app.finish_sidebar_focus(parent);
                    } else {
                        app.surface_pending_inactive_thread_interactive_requests()
                            .await?;
                    }
                    Ok(())
                } else {
                    result
                }
            }
            Self::ReaderParent(_, focus) => {
                let result = Box::pin(ready.select(app, tui, server, child)).await;
                if app.current_displayed_thread_id() == Some(child) {
                    app.chat_widget.protect_reader_handoff();
                    result?;
                    Box::pin(app.finish_reader_focus(tui, server, child, focus)).await
                } else {
                    result
                }
            }
            Self::PreviousReader(tab) => {
                Box::pin(app.restore_previous_reader(tui, server, tab, child, ready)).await
            }
            Self::CloseReader(agent) => {
                if let Err(error) =
                    Box::pin(app.finish_sidebar_close(tui, server, SidebarTab::Subagents, ready))
                        .await
                {
                    app.chat_widget.add_error_message(error.to_string());
                }
                if app.current_displayed_thread_id() != Some(agent) {
                    app.chat_widget.protect_reader_handoff();
                }
                Ok(())
            }
            Self::Link(_) => {
                // Capture the return path only when the handoff actually starts.
                app.follow_sidebar_link(tui, server, sidebar_visibility::Link::Agent(child, ready))
                    .await
            }
            Self::Tab(_) | Self::RestoreReader | Self::Chooser | Self::CloseSide(_) => {
                let result = app
                    .open_sidebar_agent(tui, server, child, AgentOpening::Manual(ready))
                    .await;
                if self != Self::Chooser && app.current_displayed_thread_id() == Some(child) {
                    app.chat_widget.protect_reader_handoff();
                    if self == Self::RestoreReader {
                        app.zoomed_thread = None;
                    } else if let Self::CloseSide(side) = self {
                        result?;
                        return sidebar_close::start_removal(
                            app,
                            tui,
                            server,
                            side,
                            sidebar_close::Action::CloseTab,
                        )
                        .await;
                    }
                } else if self == Self::RestoreReader {
                    let pane = app.sidebar_mut();
                    pane.show(SidebarContent::Subagents, sidebar::PaneFocus::Main);
                    pane.hide();
                }
                result
            }
        }
    }
}

pub(super) struct Switch {
    pub(super) destination: Destination,
    pub(super) target: Target,
    pub(super) request: Option<Uuid>,
    pub(super) click: Option<Box<crate::app_event::PanePress>>,
    source: ThreadViewId,
    // A cold Back may precede rediscovery. Only pin a known visibility;
    // archive and delete notifications cancel even an unlisted target.
    visibility: Option<AgentPickerThreadVisibility>,
    draft: String,
    pasted: bool,
    pub(super) close_hold: Option<Arc<()>>,
    warm: Option<warm::WarmRead>,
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
    pub(super) fn switching_reader_focus(&self) -> bool {
        self.saved_openings.agent.as_ref().is_some_and(|intent| {
            matches!(
                intent.destination,
                Destination::Approval(_)
                    | Destination::CloseReader(_)
                    | Destination::CloseSide(_)
                    | Destination::Tab(SidebarContent::Chat(_))
                    | Destination::PreviousReader(_)
                    | Destination::ReaderParent(_, _)
                    | Destination::DockedReader
                    | Destination::FocusSidebar
            )
        })
    }

    pub(super) async fn pick_agent(
        &mut self,
        tui: &mut tui::Tui,
        server: &mut AppServerSession,
        child: ThreadId,
    ) -> Result<()> {
        self.pick_agent_into(tui, server, child, Destination::Conversation)
            .await
    }

    pub(super) async fn pick_agent_into(
        &mut self,
        tui: &mut tui::Tui,
        server: &mut AppServerSession,
        child: ThreadId,
        destination: Destination,
    ) -> Result<()> {
        self.take_agent_switch();
        let approval = matches!(destination, Destination::Approval(_));
        let Some(parent) = self.primary_thread_id else {
            if approval {
                return Ok(());
            }
            return destination
                .select(self, tui, server, child, Ready::Select)
                .await;
        };
        let target = Target {
            parent,
            child,
            backend_id: server.backend_id(),
        };
        let channel = self.threads.thread_event_channels.get(&child);
        let restoring = child != parent
            && channel.is_some_and(|c| c.attachment() == ThreadEventAttachment::DisconnectedAgent);
        let cached = channel.is_some()
            && !restoring
            && !self.saved_openings.busy(target.backend_id.thread(child));
        // An approval is tied to a live channel, never an invitation to reopen
        // a retired worker. It can arrive before picker discovery.
        if approval && (!cached || self.should_attach_live_thread_for_selection(child)) {
            return Ok(());
        }
        let visible = self.threads.agent_navigation.is_visible(child);
        let undiscovered_approval = approval && self.threads.agent_navigation.get(&child).is_none();
        let hidden_link = !visible
            && matches!(
                destination,
                Destination::Link(_) | Destination::PreviousReader(_)
            );
        let cached_archive = hidden_link
            && channel.is_some_and(|channel| {
                channel.archived && channel.attachment() == ThreadEventAttachment::ReplayOnly
            });
        if (child == parent && (!cached || self.active_side_parent_thread_id() == Some(parent)))
            || self.current_displayed_thread_id() == Some(child)
            // A retained reader can predate picker rediscovery after a root switch.
            || (!visible && matches!(destination, Destination::Tab(_) | Destination::RestoreReader | Destination::CloseSide(_)))
            || (hidden_link && restoring)
            || (cached
                && !cached_archive
                && ((!visible && !undiscovered_approval) || self.should_attach_live_thread_for_selection(child)))
            || self.threads.side_threads.contains_key(&child)
            || (self.chat_widget.has_active_view() && !approval)
            || self.reconnect.offline
            || self
                .check_thread_owner(server.backend_id().thread(child))
                .is_err()
        {
            return destination
                .select(self, tui, server, child, Ready::Select)
                .await;
        }
        let visibility = if undiscovered_approval {
            None
        } else if !hidden_link {
            Some(AgentPickerThreadVisibility::Visible)
        } else if matches!(destination, Destination::PreviousReader(_))
            && channel.is_none()
            && self.threads.agent_navigation.get(&child).is_none()
        {
            None
        } else {
            Some(AgentPickerThreadVisibility::Hidden)
        };
        if self.threads.overview.blocks_open(&child) || !self.can_select_thread() {
            return Ok(());
        }
        if let Some(pane) = self.threads.sidebars.get_mut(&self.sidebar_parent()) {
            pane.agents.pending_link = None;
            if destination != Destination::Conversation {
                // A previous saved-chat or file request no longer owns chooser focus.
                pane.opening = None;
                pane.focus_document_request = None;
            }
        }
        self.saved_openings.agent = Some(Switch {
            target,
            destination,
            click: None,
            visibility,
            request: None,
            pasted: false,
            // A finishing turn must not submit the queue just confirmed for discard.
            close_hold: matches!(destination, Destination::CloseSide(_))
                .then(|| self.chat_widget.pause_input_for_resume_handoff()),
            warm: None,
            source: self.chat_widget.view_id().clone(),
            draft: String::new(),
        });
        self.cancel_pending_key_chord();
        let hint = vec![("Switching chats…".into(), "esc to cancel".into())];
        if let Destination::Approval(id) = destination {
            self.chat_widget.set_approval_navigation_hint(
                id,
                Some(crate::bottom_pane::footer_hint_items_line(&hint)),
            );
        } else {
            self.chat_widget.set_footer_hint_override(Some(hint));
        }
        if cached {
            self.start_warm_read(server, child);
        } else {
            self.start_waiting_agent(tui, server).await;
        }
        tui.frame_requester().schedule_frame();
        Ok(())
    }

    pub(super) fn wants_agent(
        &self,
        tui: &tui::Tui,
        target: Target,
        request: Option<Uuid>,
    ) -> bool {
        self.saved_openings.agent.as_ref().is_some_and(|intent| {
            intent.target == target
                && match intent.destination {
                    Destination::Conversation | Destination::Approval(_) => true,
                    Destination::Link(source) => self.sidebar_agent_link_root(tui, source) == Some(target.parent)
                        && self.is_confirmed_sidebar_agent(target.parent, target.child),
                    Destination::Chooser => self.current_displayed_thread_id() == Some(target.parent)
                        && self.chooser_focus().is_some()
                        && self.sidebar_chooser_available()
                        && self.is_confirmed_sidebar_agent(target.parent, target.child),
                    Destination::Tab(_) | Destination::RestoreReader =>
                        self.is_confirmed_sidebar_agent(target.parent, target.child)
                            && self.reader_tab_target() == Some((target.child, intent.destination)),
                    Destination::CloseSide(side) =>
                        self.current_displayed_thread_id() == Some(side)
                            && self.is_confirmed_sidebar_agent(target.parent, target.child)
                            && self.reader_tab_target() == Some((target.child, Destination::Tab(SidebarContent::Chat(side))))
                            && self.sidebar().and_then(|pane| pane.recent_tab(Some(SidebarTab::Chat(side))))
                                == Some(SidebarTab::Subagents),
                    Destination::DockedReader | Destination::FocusSidebar =>
                        self.current_displayed_thread_id() == Some(target.parent)
                        && self.docked_agent() == Some((target.parent, target.child))
                        && self.is_confirmed_sidebar_agent(target.parent, target.child),
                    Destination::PreviousReader(tab) => self.previous_reader(tab) == Some(target.child),
                    Destination::ReaderParent(agent, _) | Destination::CloseReader(agent) => target.child == target.parent
                        && self.displayed_docked_agent() == Some((target.parent, agent)),
                    Destination::ReturnToChooser(agent) => target.child == target.parent
                        && self.displayed_docked_agent() == Some((target.parent, agent))
                        && !self.has_sidebar_link_history(),
                }
                && intent.visibility.is_none_or(|expected| {
                    self.threads.agent_navigation.is_visible(target.child)
                        == matches!(expected, AgentPickerThreadVisibility::Visible)
                })
                && self.switch_source_ready(intent.destination)
                && intent.request == request
                && &intent.source == self.chat_widget.view_id()
        }) && !self.reconnect.offline
            && self.primary_thread_id == Some(target.parent)
            && self
                .check_thread_owner(target.backend_id.thread(target.child))
                .is_ok()
            && !self.threads.overview.blocks_open(&target.child)
            && !self.threads.side_threads.contains_key(&target.child)
            && !self.chat_widget.has_misalignment_policy_violation()
            // The foreground completion can overtake a request already routed to
            // the source. Let its widget process that prompt before changing focus.
            && !self.active_thread_channel().is_some_and(|channel| {
                channel.pending_events.iter().any(|event| {
                    matches!(event, ThreadBufferedEvent::Request(request)
                        if self.threads.pending_app_server_requests.contains_server_request(request))
                })
            })
            && self.overlay.is_none()
    }

    pub(super) async fn start_waiting_agent(
        &mut self,
        tui: &tui::Tui,
        server: &mut AppServerSession,
    ) {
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
            || !self.wants_agent(tui, target, /*request*/ None)
            || !self.can_select_thread()
        {
            self.take_agent_switch();
            return;
        }
        let channel = self.threads.thread_event_channels.get(&child);
        if channel.is_some_and(|c| {
            c.attachment() != ThreadEventAttachment::DisconnectedAgent
                || child == target.parent
                || c.archived
        }) {
            self.take_agent_switch();
            return;
        }
        let restoring = channel.is_some();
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
            let result =
                if !restoring && read.as_ref().is_err_and(App::is_terminal_thread_read_error) {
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
        let mut pending = self.saved_openings.agent.take()?;
        if &pending.source != self.chat_widget.view_id() {
            return None;
        }
        if let Some(hold) = pending.close_hold.take() {
            // The scoped release reaches Side only if it stays selected.
            self.chat_widget
                .event_sender()
                .send(AppEvent::ResumeQueuedInput(hold));
        }
        if let Destination::Approval(id) = pending.destination {
            self.chat_widget
                .set_approval_navigation_hint(id, /*hint*/ None);
        } else {
            self.chat_widget.set_footer_hint_override(/*items*/ None);
        }
        Some(pending)
    }

    fn switch_source_ready(&self, destination: Destination) -> bool {
        !self.chat_widget.has_pending_protected_request()
            && match destination {
                // A queued or replacement approval must not inherit the previous shortcut.
                Destination::Approval(id) => self
                    .chat_widget
                    .approval_prompt()
                    .is_some_and(|(prompt, _)| prompt == id),
                _ => !self.chat_widget.has_active_view(),
            }
    }

    pub(super) fn agent_switch_input(
        &mut self,
        event: &mut TuiEvent,
    ) -> ControlFlow<Option<ThreadId>> {
        if self.overlay.is_some()
            || self
                .saved_openings
                .agent
                .as_ref()
                .is_some_and(|intent| !self.switch_source_ready(intent.destination))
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
        if matches!(pending.destination, Destination::Approval(_))
            && let TuiEvent::Key(key) = event
            && key.kind != KeyEventKind::Release
        {
            // A key first pressed during the wait must not decide the approval on repeat.
            self.thread_views
                .current_mut()
                .chat_widget
                .suppress_current_view_key_until_release(
                    KeyBinding::from_event(*key),
                    Instant::now(),
                    crate::activation_key_guard::ActivationKeySuppression::ViewTransition,
                );
        }
        // A short gesture may finish before the metadata read. Keep only its final
        // drag position and release; never leave a replayed press held down.
        if let Some(click) = &mut pending.click {
            match event {
                TuiEvent::FocusLost | TuiEvent::Resume => pending.click = None,
                TuiEvent::Mouse(mouse) if click.release.is_none() => match mouse.kind {
                    MouseEventKind::Drag(MouseButton::Left) => click.drag = Some(*mouse),
                    MouseEventKind::Up(MouseButton::Left) => click.release = Some(*mouse),
                    MouseEventKind::Down(_) => pending.click = None,
                    _ => {}
                },
                _ => {}
            }
        }
        let navigating = pending.destination.is_reader_navigation();
        // Never replay activation keys, shortcuts or pointer clicks into a different view.
        match event {
            // A reader link or return is navigation, not a draft. Never replay a paste or
            // let the initiating Escape repeat cancel its own return.
            TuiEvent::Paste(_) if navigating => {}
            TuiEvent::Key(key) if navigating && key.kind == KeyEventKind::Repeat => {}
            TuiEvent::Key(key) if key.kind != KeyEventKind::Release => {
                if crate::key_hint::plain(KeyCode::Esc).is_press(*key)
                    || crate::key_hint::ctrl(KeyCode::Char('c')).is_press(*key)
                {
                    self.take_agent_switch();
                } else if pending.destination == Destination::Conversation
                    && pending.draft.is_empty()
                    && let Some(direction) =
                        AgentNavigationDirection::from_key(*key, !self.enhanced_keys_supported)
                {
                    let selected = self
                        .threads
                        .agent_navigation
                        .adjacent_thread_id(Some(pending.target.child), direction);
                    self.take_agent_switch();
                    return ControlFlow::Break(selected);
                } else if !navigating && (key.modifiers - KeyModifiers::SHIFT).is_empty() {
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
        pending: Option<Switch>,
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
        let Some(pending) = pending else {
            // The new connection confirmed this agent's permissions, even if the
            // user canceled focus. Do not change the displayed thread's overrides.
            if live {
                self.threads.pending_server_profiles.remove(&child);
                self.threads
                    .overview
                    .requested_permission_profiles
                    .remove(&child);
            }
            self.refresh_pending_thread_approvals().await;
            return Ok(());
        };
        let mode = if live {
            SelectionMode::Live
        } else {
            SelectionMode::ReplayOnly
        };
        pending
            .destination
            .select(
                self,
                tui,
                server,
                child,
                Ready::Prepared(Selection {
                    mode,
                    source: thread_attachment::SelectionSource::Attached,
                }),
            )
            .await?;
        if live {
            self.apply_switch_input(child, pending);
        }
        Ok(())
    }

    fn apply_switch_input(&mut self, child: ThreadId, pending: Switch) {
        if let Some(click) = pending.click
            && self.current_displayed_thread_id() == Some(child)
            && !self.chat_widget.has_pending_protected_request()
        {
            self.app_event_tx
                .send(AppEvent::SidePanePressAfterReplay(click));
        }
        if !pending.draft.is_empty()
            && (pending.destination == Destination::Conversation
                || !self.threads.agent_navigation.is_parent_owned(child))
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
