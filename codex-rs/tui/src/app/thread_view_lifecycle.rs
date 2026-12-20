//! Install a conversation's chat widget and paint its saved history. Terminal-wide
//! state, including the yank register and last-written title, follows focus into the new widget.

use super::thread_attachment::SelectionMode;
use super::*;
use crate::streaming::commit_tick::CommitTickScope;

impl App {
    pub(super) async fn render_thread_snapshot(
        &mut self,
        tui: &mut tui::Tui,
        app_server: &mut AppServerSession,
        thread_id: ThreadId,
        mut snapshot: ThreadEventSnapshot,
        selection: Option<SelectionMode>,
    ) -> Result<()> {
        let mut config = self.config.clone();
        if !self.threads.side_threads.contains_key(&thread_id)
            && let Some(session) = snapshot
                .session
                .as_ref()
                .filter(|session| session.is_user_fork())
        {
            // Saved user forks retain their selected tier across view rebuilds.
            config.service_tier = session.service_tier.clone();
        }
        let retain_side_view = self.side_retention_enabled(tui);
        let preserve_screen = self.prepare_screen_for_selection(tui, thread_id);
        let scrollback_side_switch = self.scrollback_side_chats_enabled()
            && (self.selection_side_parent(thread_id).is_some()
                || self
                    .current_displayed_thread_id()
                    .and_then(|id| self.selection_side_parent(id))
                    .is_some());
        let mut init = self.chatwidget_init_for_forked_or_resumed_thread(
            tui, config, /*initial_user_message*/ None,
        );
        if let Some(session) = &snapshot.session
            && session.model_provider_id != self.chat_widget.quota_provider_id()
        {
            let account = app_server
                .read_thread_account(session)
                .await
                .unwrap_or_default();
            self.apply_session_account(&mut init, account);
        }
        let presented = preserve_screen.then(|| std::mem::take(&mut self.conversation_frame));
        self.replace_chat_widget_for_session(
            ChatWidget::new_with_app_event(init),
            snapshot.session.as_ref(),
            Some(thread_id),
        );
        if let Some(frame) = presented {
            self.conversation_frame = frame;
        }
        self.prepare_focused_widget(tui, app_server, thread_id);
        if retain_side_view {
            // Even a superseding selection must leave queued history its original cells and view.
            tui.clear_pending_history_lines();
            if !preserve_screen {
                tui.clear_for_thread_switch()?;
            }
        } else {
            self.reset_for_thread_switch(tui)?;
        }
        self.pending_thread_switch_resets += 1;
        self.app_event_tx.send(if preserve_screen {
            AppEvent::ResetTranscriptForThreadSwitchPreservingScreen
        } else {
            AppEvent::ResetTranscriptForThreadSwitch
        });
        // The channel owns the draft until screen preparation succeeds. Reconnect
        // supplies its own reconciled input and must not resume the queue here.
        if selection.is_some() {
            let channel = &self.threads.thread_event_channels[&thread_id];
            snapshot.input_state = channel
                .store
                .lock()
                .await
                .input_state
                .take()
                .or(self.agents_overview.input_states.remove(&thread_id));
        }
        self.replay_thread_snapshot(snapshot, selection == Some(SelectionMode::Live));
        self.app_event_tx
            .send(AppEvent::RestoreBackgroundTerminals(thread_id));
        archived_thread::show_cached_read_only_thread(self, thread_id);
        if tui.is_owned_screen() {
            self.chat_widget
                .run_commit_tick_with_scope(CommitTickScope::Replay);
        }
        if tui.is_owned_screen() || scrollback_side_switch {
            // Hold drawing and input through the history events emitted by replay.
            self.pending_thread_switch_resets += 1;
            self.app_event_tx
                .send(AppEvent::SideReplayFinished(thread_id));
        }
        Ok(())
    }

    fn selection_side_parent(&self, id: ThreadId) -> Option<ThreadId> {
        if let Some((parent, agent)) = self.docked_agent()
            && (id == parent || id == agent)
        {
            return Some(parent);
        }
        self.threads
            .side_threads
            .get(&self.side_pair_key(id)?)
            .map(|side| side.parent_thread_id)
    }

    fn prepare_screen_for_selection(&mut self, tui: &tui::Tui, thread_id: ThreadId) -> bool {
        let docked_resume = self.docked_task_opening(tui);
        if let Some((parent, agent)) = self.docked_agent()
            && matches!(self.current_displayed_thread_id(), Some(id) if id != thread_id)
            && (thread_id == parent || thread_id == agent)
        {
            self.sidebar_mut().focus_document_request = None;
        }
        // A linked reader can replace another without repainting Main.
        let replacing_reader = self.docked_agent().is_some_and(|(parent, agent)| {
            agent == thread_id
                && self.threads.side_companions.contains_key(&parent)
                && self
                    .current_displayed_thread_id()
                    .is_some_and(|old| self.is_confirmed_sidebar_agent(parent, old))
        });
        let preserve_screen = self.side_retention_enabled(tui)
            && (docked_resume
                || replacing_reader
                || self.selection_side_parent(thread_id).is_some_and(|parent| {
                    self.current_displayed_thread_id()
                        .and_then(|id| self.selection_side_parent(id))
                        == Some(parent)
                }));
        self.startup_protected_input_boundary |= docked_resume;
        preserve_screen
    }

    fn prepare_focused_widget(
        &mut self,
        tui: &tui::Tui,
        app_server: &AppServerSession,
        thread_id: ThreadId,
    ) {
        self.chat_widget
            .set_task_mentions_enabled(app_server.task_tools_available(thread_id));
        self.chat_widget
            .note_rendered_width(tui.terminal.last_known_screen_size.width);
        archived_thread::show_cached_read_only_thread(self, thread_id);
        if self.threads.agent_navigation.is_parent_owned(thread_id) {
            self.chat_widget.set_parent_owned_thread();
        }
    }

    /// Replaces the chat widget, carrying composer preferences and the editor yank, and
    /// re-seeding collab metadata from the navigation cache.
    ///
    /// Thread switches reconstruct the `ChatWidget`, which loses the `collab_agent_metadata` map.
    /// This helper copies every known nickname/role from `AgentNavigationState` into the
    /// replacement widget so that replayed collab items render agent names immediately.
    pub(super) fn replace_chat_widget(&mut self, chat_widget: ChatWidget) {
        self.replace_chat_widget_for_session(
            chat_widget,
            /*session*/ None,
            self.active_thread_id(),
        );
    }

    pub(super) fn replace_chat_widget_for_session(
        &mut self,
        chat_widget: ChatWidget,
        session: Option<&ThreadSessionState>,
        thread_id: Option<ThreadId>,
    ) {
        self.conversation_frame = Default::default();
        self.statusline_picker = None;
        self.pending_right_click_paste = None;
        self.chat_widget.cancel_image_paste();
        self.config_notification_test_pending = None;
        if !self.chat_widget.realtime_conversation_is_running() {
            self.retain_realtime_replay_state_before_replace();
        }
        self.commit_animation = None;
        let mut previous = std::mem::replace(&mut self.chat_widget, chat_widget);
        self.bind_thread_view(thread_id);
        let chat_widget = &mut self.thread_views.current_mut().chat_widget;
        chat_widget.inherit_view_transition_key_guard(&mut previous);
        chat_widget.daybreak_refresh_pending = session.is_some() && previous.thread_id().is_some();
        chat_widget.fork_in_progress = previous.fork_in_progress;
        // Transfer the last-written terminal title to the replacement widget
        // so it knows what OSC title is currently displayed. Without this, the
        // new widget would redundantly clear and rewrite the same title, causing
        // a visible flicker in some terminals.
        let previous_terminal_title = previous.last_terminal_title.take();
        if chat_widget.last_terminal_title.is_none() {
            chat_widget.last_terminal_title = previous_terminal_title;
        }
        chat_widget.config_panel_tui = previous.config_panel_tui.clone();
        chat_widget.config_panel_tui.mouse_scroll_speed =
            chat_widget.local_settings.tui.mouse_scroll_speed;
        chat_widget.statusline_feature_enabled = previous.statusline_feature_enabled;
        chat_widget.remote_connection = previous.remote_connection.clone();
        chat_widget.snapshot_local_images = self.app_server_target.uses_remote_workspace();
        chat_widget.thread_params_mode = previous.thread_params_mode;
        chat_widget.app_server_path_convention = previous.app_server_path_convention;
        chat_widget.pending_cloud_turn_settings = previous.pending_cloud_turn_settings.clone();
        chat_widget.set_local_worktree_operations(previous.local_worktree_operations);
        chat_widget.windows_sandbox_local_server = previous.windows_sandbox_local_server;
        chat_widget.windows_sandbox_host = WindowsSandboxHost::Unknown;
        #[cfg(any(target_os = "windows", test))]
        {
            chat_widget.windows_sandbox_elevated_setup_complete =
                previous.windows_sandbox_elevated_setup_complete;
        }
        // Different providers can report identical account details.
        let provider_changed = session.is_some_and(|session| {
            let provider = &session.model_provider_id;
            provider != previous.quota_provider_id()
                || chat_widget.config_ref().model_providers.get(provider)
                    != previous.config_ref().model_providers.get(provider)
        });
        let quota_changed = provider_changed || previous.provider_usage_changed(session);
        let lost_chatgpt_account =
            previous.has_chatgpt_account() && !chat_widget.has_chatgpt_account();
        if quota_changed || lost_chatgpt_account {
            self.rate_limit_hard_stop_generation =
                self.rate_limit_hard_stop_generation.wrapping_add(1);
            self.rate_limit_refresh_state.invalidate_recovery();
        } else if self.rate_limit_refresh_state.has_pending_recovery() {
            chat_widget.hold_rate_limit_recovery();
        }
        if chat_widget.status_account_display() == previous.status_account_display()
            && chat_widget.has_chatgpt_account() == previous.has_chatgpt_account()
        {
            if !quota_changed {
                chat_widget.inherit_backend_banner_state(&mut previous);
            } else if !provider_changed {
                chat_widget.inherit_provider_spend_warning(&mut previous);
            }
            chat_widget.inherit_security_setup(&mut previous);
        }
        chat_widget.inherit_system1_warnings(&mut previous);
        chat_widget
            .picker_usage_mut()
            .inherit(previous.picker_usage_mut());
        for (thread_id, entry) in self.threads.agent_navigation.ordered_threads() {
            chat_widget.set_collab_agent_metadata(
                thread_id,
                entry.agent_nickname.clone(),
                entry.agent_role.clone(),
            );
        }
        chat_widget.restore_kill_buffer_snapshot(previous.take_kill_buffer_snapshot());
        crate::markdown_render::preferences::init(chat_widget.local_settings.tui.rendering);
        self.retire_widget(previous);
        thread_links::defer_parent_input(&mut self.thread_views);
        self.refresh_agent_picker();
    }
}
