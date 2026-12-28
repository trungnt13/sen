//! Server RPCs own lifecycle outcomes; cache cleanup follows the backend's removal scope.
//! Archives finish in the background. Deletes defer task notifications in a modal.
//! Removing the current root leaves an unattached dashboard.

use super::App;
use super::agents_overview::AGENTS_OVERVIEW_VIEW_ID;
use super::agents_overview_discovery::is_overview_root;
use crate::app_event::AgentsOverviewAction;
use crate::app_event::AppEvent;
use crate::app_event::OverviewRemoval;
use crate::app_server_session::AppServerSession;
use crate::backend_id::BackendId;
use crate::bottom_pane::BottomPaneView;
use crate::bottom_pane::SelectionItem;
use crate::bottom_pane::SelectionViewParams;
use crate::render::renderable::Renderable;
use crate::tui;
use crate::wrapping::word_wrap_lines;
use codex_app_server_client::TypedRequestError;
use codex_app_server_protocol::ClientRequest;
use codex_app_server_protocol::RequestId;
use codex_app_server_protocol::SessionSource;
use codex_app_server_protocol::ThreadLoadedListParams;
use codex_app_server_protocol::ThreadSectionMoveParams;
use codex_app_server_protocol::ThreadSectionMoveResponse;
use codex_protocol::ThreadId;
use codex_protocol::protocol::SubAgentSource;
use codex_state::PINNED_THREAD_SECTION_ID;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Stylize;
use ratatui::text::Line;
use ratatui::widgets::Paragraph;
use std::collections::HashSet;
use std::future::Future;
use tokio_stream::Stream;
use tokio_stream::StreamExt;
use uuid::Uuid;

pub(super) const ACTION_VIEW_ID: &str = "agents-overview-action";

struct LifecycleHeader(Vec<Line<'static>>);

impl Renderable for LifecycleHeader {
    fn render(&self, area: Rect, buf: &mut Buffer) {
        Renderable::render(
            &Paragraph::new(word_wrap_lines(&self.0, usize::from(area.width))),
            area,
            buf,
        );
    }

    fn desired_height(&self, width: u16) -> u16 {
        word_wrap_lines(&self.0, usize::from(width)).len() as u16
    }
}

/// Keep browsing responsive without queuing actions against a locked server.
pub(super) async fn run_lifecycle_modal<T>(
    tui: &mut tui::Tui,
    app: &mut App,
    operation: impl Future<Output = T>,
    events: impl Stream<Item = tui::TuiEvent> + Unpin,
) -> color_eyre::Result<T> {
    let screen_size = tui.prepare_draw_size()?;
    app.handle_draw_pre_render(tui, screen_size)?;
    app.render_chat_widget_frame(tui, screen_size)?;
    let mut events = events.fuse();
    tokio::pin!(operation);
    let result = loop {
        tokio::select! {
            biased;
            result = &mut operation => break result,
            Some(event) = events.next() => {
                let screen_size = tui.screen_size_for_event(&event)?;
                if matches!(&event, tui::TuiEvent::Paste(_) | tui::TuiEvent::FocusLost) {
                    app.cancel_pending_key_chord();
                }
                let dock_owns_input = app.workspace_center_owns_input();
                let dashboard_active = dock_owns_input || app.chat_widget
                    .selected_index_for_active_view(AGENTS_OVERVIEW_VIEW_ID)
                    .is_some();
                match event {
                    tui::TuiEvent::Key(key) if dashboard_active => {
                        let (key, base_command_copy) = app.resolve_key_layout(tui, key);
                        if let Some(key) =
                            app.route_key_chord_event_with_copy(tui, key, base_command_copy)
                        {
                            if dock_owns_input {
                                if let Some(view) = &mut app.agents_overview.workspace.view {
                                    super::conversation_workspace::dispatch_docked_key(
                                        view,
                                        &mut app.thread_views.current_mut().chat_widget,
                                        key,
                                        app.routed_key_activation,
                                    );
                                }
                            } else {
                                app.thread_views.current_mut().chat_widget.handle_key_event_with_activation_key(key, app.routed_key_activation);
                            }
                        }
                        tui.frame_requester().schedule_frame();
                    }
                    tui::TuiEvent::Paste(text) if dashboard_active => {
                        if dock_owns_input {
                            if let Some(view) = &mut app.agents_overview.workspace.view {
                                view.handle_paste(text);
                            }
                        } else {
                            app.chat_widget.handle_paste(text);
                        }
                        tui.frame_requester().schedule_frame();
                    }
                    tui::TuiEvent::Key(_) | tui::TuiEvent::Paste(_) | tui::TuiEvent::FocusLost | tui::TuiEvent::Mouse(_) => {}
                    tui::TuiEvent::Draw | tui::TuiEvent::Resize(_) | tui::TuiEvent::Resume | tui::TuiEvent::FocusGained => {
                        app.expire_pending_key_chord(tui);
                        app.render_chat_widget_frame(tui, screen_size)?;
                    }
                }
            }
        }
    };
    tui.frame_requester().schedule_frame();
    Ok(result)
}

impl App {
    pub(super) fn toggle_agents_overview_pin(
        &mut self,
        app_server: &AppServerSession,
        thread_id: ThreadId,
        pinned: bool,
    ) {
        if self.agents_overview.pending_pin_change.is_some() {
            return;
        }
        let request_id = Uuid::new_v4();
        self.agents_overview.pending_pin_change = Some((request_id, app_server.backend_id()));
        let backend_id = app_server.backend_id();
        let request_handle = app_server.request_handle();
        let app_event_tx = self.app_event_tx.clone();
        tokio::spawn(async move {
            let result = request_handle
                .request_typed::<ThreadSectionMoveResponse>(ClientRequest::ThreadSectionMove {
                    request_id: RequestId::String(Uuid::new_v4().to_string()),
                    params: ThreadSectionMoveParams {
                        thread_id: thread_id.to_string(),
                        section_id: pinned.then(|| PINNED_THREAD_SECTION_ID.to_string()),
                        before_thread_id: None,
                    },
                })
                .await
                .map(|_| ())
                .map_err(|error| error.to_string());
            app_event_tx.send(AppEvent::AgentsOverviewPinToggled {
                backend_id,
                request_id,
                thread_id,
                pinned,
                result,
            });
        });
    }

    pub(super) fn complete_agents_overview_pin(
        &mut self,
        app_server: &AppServerSession,
        backend_id: BackendId,
        request_id: Uuid,
        thread_id: ThreadId,
        pinned: bool,
        result: Result<(), String>,
    ) {
        let Some((_, owner)) = self
            .agents_overview
            .pending_pin_change
            .filter(|(id, owner)| *id == request_id && *owner == backend_id)
        else {
            return;
        };
        self.agents_overview.pending_pin_change = None;
        match result {
            Ok(()) => {
                if let Some(Some(pinned_thread_ids)) =
                    self.agents_overview.pins_by_backend.get_mut(&owner)
                {
                    if pinned {
                        if !pinned_thread_ids.contains(&thread_id) {
                            pinned_thread_ids.push(thread_id);
                        }
                    } else {
                        pinned_thread_ids.retain(|id| *id != thread_id);
                    }
                }
            }
            Err(error) => {
                self.add_agents_overview_error(format!(
                    "Failed to {} task: {error}",
                    if pinned { "pin" } else { "unpin" }
                ));
            }
        }
        self.cancel_agents_overview_refresh(backend_id);
        self.refresh_after_overview_action(app_server, backend_id);
        self.repaint_agents_overview();
    }

    fn refresh_after_overview_action(
        &mut self,
        app_server: &AppServerSession,
        backend_id: BackendId,
    ) {
        if backend_id == app_server.backend_id() {
            self.refresh_agents_overview_threads(app_server);
        } else if let Some(handle) = self.backend_registry.request_handle(backend_id) {
            self.agents_overview.pin_refresh_requested = true;
            self.start_agents_overview_refresh_for_backend(backend_id, handle);
        }
    }

    pub(super) fn confirm_agents_overview_action(
        &mut self,
        thread_id: ThreadId,
        action: AgentsOverviewAction,
    ) {
        let Some(thread) = self
            .threads
            .overview
            .threads
            .get(&thread_id)
            .and_then(Option::as_ref)
            .or_else(|| self.threads.overview.search_matches.get(&thread_id))
        else {
            return;
        };
        let name = thread.name.as_deref().unwrap_or(&thread.preview);
        let name = name
            .trim()
            .lines()
            .next()
            .filter(|name| !name.is_empty())
            .unwrap_or("Untitled task");
        let (title, description, label) = match action {
            AgentsOverviewAction::Archive
                if self.app_server_target == crate::AppServerTarget::Cloud =>
            {
                (
                    format!("Archive “{name}”?"),
                    "This stops any running work in this task and archives it. Child agents stay unchanged. Its history can be restored from the resume picker.",
                    "Archive task",
                )
            }
            AgentsOverviewAction::Archive => (
                format!("Archive “{name}”?"),
                "This stops any running work in this task and its child agents, then archives them. Their history can be restored from the resume picker.",
                "Archive task and child agents",
            ),
            AgentsOverviewAction::Delete => (
                format!("Permanently delete “{name}”?"),
                "This stops running work and permanently deletes this task, its child agents, and its saved side chats.",
                "Permanently delete task and history",
            ),
        };
        let app_event_tx = self.app_event_tx.clone();
        self.chat_widget.show_selection_view(SelectionViewParams {
            view_id: Some(ACTION_VIEW_ID),
            header: Box::new(LifecycleHeader(vec![
                title.bold().into(),
                description.dim().into(),
            ])),
            items: vec![
                SelectionItem {
                    name: "Cancel".to_string(),
                    dismiss_on_select: true,
                    ..Default::default()
                },
                SelectionItem {
                    name: label.to_string(),
                    actions: vec![Box::new(move |_| {
                        app_event_tx.send(AppEvent::RunAgentsOverviewAction { thread_id, action })
                    })],
                    dismiss_on_select: true,
                    require_explicit_confirmation: action == AgentsOverviewAction::Delete,
                    ..Default::default()
                },
            ],
            ..SelectionViewParams::confirmation()
        });
    }

    pub(super) fn known_thread_subtree(&self, thread_id: ThreadId) -> HashSet<ThreadId> {
        let mut removed = HashSet::from([thread_id]);
        loop {
            let previous_len = removed.len();
            for (id, thread) in &self.threads.overview.threads {
                let Some(thread) = thread else { continue };
                let parent = thread
                    .parent_thread_id
                    .as_deref()
                    .and_then(|id| ThreadId::from_string(id).ok())
                    .or(match &thread.source {
                        SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
                            parent_thread_id,
                            ..
                        }) => Some(*parent_thread_id),
                        _ => None,
                    });
                if thread.session_id == thread_id.to_string()
                    || parent.is_some_and(|parent| removed.contains(&parent))
                {
                    removed.insert(*id);
                }
            }
            if removed.len() == previous_len {
                break;
            }
        }
        removed
    }

    pub(super) async fn run_agents_overview_action(
        &mut self,
        tui: &mut tui::Tui,
        app_server: &mut AppServerSession,
        thread_id: ThreadId,
        action: AgentsOverviewAction,
    ) -> color_eyre::Result<()> {
        let key = app_server.backend_id().thread(thread_id);
        let overview = &self.threads.overview;
        if self.windows_sandbox_blocks_thread_switch() || overview.blocks_archive(key) {
            return Ok(());
        }
        let archive = action == AgentsOverviewAction::Archive;
        // Cloud archives only the selected thread; Local lifecycle actions include descendants.
        let removes_subtree = action != AgentsOverviewAction::Archive
            || app_server.thread_params_mode()
                != crate::app_server_session::ThreadParamsMode::Cloud;
        // The overview may lack intermediate ancestors, or even the primary's metadata.
        let root_thread_id = self
            .primary_thread_id
            .filter(|id| self.check_thread_owner(key.backend_id.thread(*id)).is_ok());
        let mut removes_primary = root_thread_id == Some(thread_id);
        let mut attempted = false;
        let check_ancestry = archive && removes_subtree;
        let targets = if check_ancestry {
            self.known_thread_subtree(thread_id)
        } else {
            HashSet::from([thread_id])
        };
        let unchecked_primary = root_thread_id.filter(|id| {
            let cached = overview.threads.get(id).and_then(Option::as_ref);
            check_ancestry && !targets.contains(id) && !cached.is_some_and(is_overview_root)
        });
        self.prepare_agents_overview_removal(&targets);
        let hidden = !archive && self.threads.overview.hidden_threads.insert(thread_id);
        {
            let mut state = self
                .agents_overview
                .view_state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.removal = (!archive).then_some(action);
            // Confirmation may have been opened from the rename editor.
            state.rename_target = None;
        }
        let tx = self.saved_openings.tx.clone();
        let mut operation = async move |app_server: &mut AppServerSession| {
            let result = async {
                if removes_subtree
                    && let Some(primary) = root_thread_id
                    && primary != thread_id
                {
                    removes_primary = app_server
                        .thread_read(primary, /*include_turns*/ false)
                        .await?
                        .session_id
                        == thread_id.to_string();
                }
                if unchecked_primary.is_some() {
                    tx.send(AppEvent::ArchivePrimaryChecked(key, removes_primary));
                }
                attempted = true;
                match action {
                    AgentsOverviewAction::Archive => app_server.thread_archive(thread_id).await,
                    AgentsOverviewAction::Delete => {
                        app_server
                            .delete_thread_with_saved_side_chats(thread_id)
                            .await
                    }
                }
            }
            .await;
            let mut detach_primary = removes_primary && attempted;
            if detach_primary
                && result.is_err()
                && let Some(primary) = root_thread_id
            {
                // A rejected operation may have left the attachment alive. Ask the server directly.
                let mut cursor = None;
                while let Ok(page) = app_server
                    .thread_loaded_list(ThreadLoadedListParams {
                        cursor,
                        limit: None,
                    })
                    .await
                {
                    if page.data.contains(&primary.to_string()) {
                        detach_primary = false;
                        break;
                    }
                    let Some(next) = page.next_cursor else { break };
                    cursor = Some(next);
                }
            }
            let removal = OverviewRemoval {
                action,
                removes_subtree,
                attempted,
                detached: root_thread_id.filter(|_| detach_primary),
            };
            (result, removal)
        };
        if archive {
            let mut server = app_server.request_view();
            self.queue_archive(key, targets, unchecked_primary, async move {
                let (result, removal) = operation(&mut server).await;
                let result = result.map_err(|mut err| {
                    let Some(TypedRequestError::Server { source, .. }) = err.downcast_mut() else {
                        return "No valid response from the server.".into();
                    };
                    source.data = None;
                    if source.message == format!("no rollout found for thread id {thread_id}") {
                        return "No saved history for this task.".into();
                    }
                    if crate::app_server_session::is_active_writer_error(&err) {
                        return "Close this task or its agents in the other session.".into();
                    }
                    let reason = err.root_cause().to_string();
                    codex_utils_cli::sanitize_terminal_text(reason.into()).into()
                });
                (result, Some(removal))
            })
            .await;
            self.repaint_agents_overview();
            return Ok(());
        }
        self.repaint_agents_overview();
        let events = tui.event_stream();
        if let Err(error) = self
            .stop_voice_for_removed_thread(app_server, thread_id)
            .await
        {
            if hidden {
                self.threads.overview.hidden_threads.remove(&thread_id);
            }
            self.agents_overview
                .view_state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .removal = None;
            self.repaint_agents_overview();
            return Err(error);
        }
        let operation = operation(app_server);
        let outcome = run_lifecycle_modal(tui, self, operation, events).await;
        if hidden {
            self.threads.overview.hidden_threads.remove(&thread_id);
        }
        self.agents_overview
            .view_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .removal = None;
        let (result, removal) = outcome?;
        if result.is_ok() {
            let mut removed = self.known_thread_subtree(thread_id);
            removed.extend(removal.detached);
            self.prepare_agents_overview_removal(&removed);
            for removed_id in removed {
                self.threads.overview.clear_unused_startup(removed_id);
                self.remove_agents_overview_thread(removed_id);
                self.threads.overview.activity.remove(&removed_id);
                self.threads.overview.last_messages.remove(&removed_id);
                self.threads.overview.usage.remove(&removed_id);
                self.threads.overview.refresh_thread_ids.remove(&removed_id);
                self.agents_overview.input_states.remove(&removed_id);
                self.threads
                    .overview
                    .dispatched_requests
                    .remove(&removed_id);
            }
        }
        let result = result.map_err(|error| format!("{error:#}"));
        self.finish_overview_removal(tui, app_server, key.backend_id, removal, result)
            .await
    }

    pub(super) async fn finish_overview_removal(
        &mut self,
        tui: &mut tui::Tui,
        app_server: &mut AppServerSession,
        backend_id: BackendId,
        removal: OverviewRemoval,
        result: Result<(), String>,
    ) -> color_eyre::Result<()> {
        let (action, attempted) = (removal.action, removal.attempted);
        let detach_primary = backend_id == app_server.backend_id()
            && removal.detached.is_some()
            && removal.detached == self.primary_thread_id;
        if attempted {
            // Discard reads started before the mutation after recording the removed threads.
            self.cancel_agents_overview_refresh(backend_id);
        }
        if detach_primary {
            self.agents_overview.selection_after_removal = self
                .agents_overview
                .selection_after_removal
                .or_else(|| self.overview_selected_thread_id());
            self.reset_for_thread_switch(tui)?;
            let action_views: Vec<_> =
                std::iter::from_fn(|| self.chat_widget.take_active_view(ACTION_VIEW_ID)).collect();
            self.detach_current_thread_for_navigation(app_server, /*destination*/ None)
                .await;
            self.reset_after_leaving_thread(tui).await;
            self.open_agents_overview(app_server);
            for view in action_views.into_iter().rev() {
                self.chat_widget.show_bottom_pane_view(view);
            }
        } else {
            self.repaint_agents_overview();
            if attempted && (!self.reconnect.offline || backend_id != app_server.backend_id()) {
                self.refresh_after_overview_action(app_server, backend_id);
            }
        }
        if let Err(error) = result {
            let verb = match action {
                AgentsOverviewAction::Archive => "archive",
                AgentsOverviewAction::Delete => "delete",
            };
            let in_overview =
                self.agents_overview_has_focus() || self.chat_widget.active_view_is(ACTION_VIEW_ID);
            if action == AgentsOverviewAction::Archive && !in_overview {
                self.chat_widget
                    .add_error_message(format!("Could not archive task {error}"));
                return Ok(());
            }
            let mut header = vec![
                format!("Could not {verb} task").red().bold().into(),
                format!("{error:#}").red().into(),
            ];
            if attempted {
                header.push(
                    "Work may have stopped. Resume the task to continue, or retry the action."
                        .dim()
                        .into(),
                );
            }
            self.chat_widget.show_selection_view(SelectionViewParams {
                view_id: Some(ACTION_VIEW_ID),
                header: Box::new(LifecycleHeader(header)),
                items: vec![SelectionItem {
                    name: "Back to agents".to_string(),
                    dismiss_on_select: true,
                    ..Default::default()
                }],
                ..SelectionViewParams::picker()
            });
        }

        Ok(())
    }
}

#[cfg(test)]
#[path = "agents_overview_action_progress_tests.rs"]
mod progress_tests;
