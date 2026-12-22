//! Route queued server updates and widget callbacks to the selected presentation.
//! Reopening a thread creates a new widget lifetime, even for the same native ID.

use super::thread_views::ThreadView;
use super::view_history::HistoryOutput;
use super::*;

impl App {
    /// During a fullscreen switch the destination cannot draw or accept input until replay
    /// finishes. Apply adjacent inserts in order without polling the whole app for each cell.
    pub(super) fn route_queued_event(
        &mut self,
        tui: &mut tui::Tui,
        server: &AppServerSession,
        event: AppEvent,
        queue: &mut tokio::sync::mpsc::UnboundedReceiver<AppEvent>,
    ) -> Option<AppEvent> {
        // Yield regularly even on very large transcripts. Never read past a control event.
        let queued = std::iter::once(event).chain(std::iter::from_fn(|| queue.try_recv().ok()));
        for event in queued.take(/*n*/ 128) {
            let event = self.accept_backend_completion(event)?;
            let event = self.route_thread_view_event(server, event)?;
            if self.pending_thread_switch_resets == 0 || !tui.is_owned_screen() {
                return Some(event);
            }
            let AppEvent::InsertHistoryCell(mut cell) = event else {
                return Some(event);
            };
            if cell.as_any().is::<history_cell::SessionInfoCell>() {
                return Some(AppEvent::InsertHistoryCell(cell));
            }
            self.prepare_collab_history(server, cell.as_mut());
            self.insert_history_cell(tui, cell);
        }
        None
    }

    pub(super) fn deliver_view_event(&mut self, thread_id: ThreadId, event: ThreadBufferedEvent) {
        if self.active_thread_id() == Some(thread_id) {
            self.ensure_thread_channel(thread_id)
                .pending_events
                .push_back(event);
        }
    }

    pub(super) fn request_follow_transcript(&self) {
        self.chat_widget
            .event_sender()
            .send(AppEvent::FollowTranscript);
    }

    /// Unwrap before app-wide dispatch, including the outer loop's backend picker.
    /// Events addressed to a retired widget cannot act on its replacement.
    pub(super) fn route_thread_view_event(
        &mut self,
        server: &AppServerSession,
        event: AppEvent,
    ) -> Option<AppEvent> {
        let AppEvent::ThreadViewEvent { view_id, mut event } = event else {
            return Some(event);
        };
        if self.chat_widget.view_id() == &view_id {
            if let AppEvent::CodexOp(AppCommand::UserTurn {
                client_user_message_id,
                ..
            }) = &*event
                && !self
                    .chat_widget
                    .accept_user_turn_dispatch(client_user_message_id)
            {
                return None;
            }
            return Some(*event);
        }
        // These events address persistent stores independently of the displayed backend.
        if matches!(
            &*event,
            AppEvent::AppendMessageHistoryEntry { .. }
                | AppEvent::LookupMessageHistoryEntry { .. }
                | AppEvent::LookupMessageHistoryBatch { .. }
        ) || (event.has_independent_destination()
            && view_id
                .backend_id
                .is_none_or(|id| id == server.backend_id()))
        {
            return Some(*event);
        }
        let key = view_id.parked_key()?;
        if self
            .thread_views
            .get_including_voice_mut(key, &mut self.background_voice)?
            .chat_widget
            .view_id()
            != &view_id
        {
            return None;
        }
        if let AppEvent::InsertHistoryCell(cell) = &mut *event
            && key.backend_id == server.backend_id()
        {
            self.prepare_collab_history(server, cell.as_mut());
            self.set_completion_agent_count(cell.as_mut());
            self.link_viewed_image(cell.as_mut());
        }
        self.thread_views
            .get_including_voice_mut(key, &mut self.background_voice)?
            .apply_background_event(*event);
        None
    }
}

impl AppEvent {
    /// These consumers already route by origin (or own a terminal-wide resource).
    fn has_independent_destination(&self) -> bool {
        self.is_allowed_from_parked_voice()
            || matches!(
                self,
                AppEvent::SubmitThreadOp { .. } | AppEvent::UserVerificationApproved { .. }
            )
    }
}

impl ThreadView {
    fn apply_background_event(&mut self, event: AppEvent) {
        let mut output = HistoryOutput::default();
        match event {
            AppEvent::InsertHistoryCell(cell) => self.insert_history_cell(&mut output, cell),
            AppEvent::CompleteBackgroundCommand(cell) => {
                self.complete_background_command(&mut output, cell);
            }
            AppEvent::McpServerNamesLoaded { request_id, names } => {
                self.chat_widget.on_mcp_server_names(request_id, names);
            }
            AppEvent::FetchMcpServerNames { request_id, .. } => {
                self.chat_widget
                    .on_mcp_server_names(request_id, /*names*/ None);
            }
            AppEvent::ConsolidateAgentMessage { .. }
            | AppEvent::ConsolidateProposedPlan(_)
            | AppEvent::CorrectFlushedAgentMessage { .. } => {
                let cwd = self.chat_widget.config_ref().cwd.clone();
                if self.apply_stream_event(&mut output, event, &cwd).finalizes {
                    self.chat_widget.note_stream_consolidation_completed();
                    self.chat_widget
                        .request_pending_usage_output_insertion_after_stream_shutdown();
                }
            }
            AppEvent::FollowTranscript => self.transcript_view.jump_to_latest(),
            AppEvent::StatusLineBranchUpdated { cwd, branch } => {
                self.chat_widget.set_status_line_branch(cwd, branch);
            }
            AppEvent::StatusLineGitSummaryUpdated { task, summary } => {
                self.chat_widget.set_status_line_git_summary(task, summary);
            }
            AppEvent::StatusLineWorkspaceHeadlineUpdated { request_id, result } => {
                self.chat_widget
                    .set_status_line_workspace_headline(request_id, result);
            }
            AppEvent::BackgroundTerminalsLoaded {
                request_id,
                terminals,
            } => {
                self.chat_widget
                    .restore_background_terminals(request_id, terminals);
            }
            AppEvent::ContextAudit(context_audit::Event::RefreshCounts {
                thread_id,
                request_id,
            }) => {
                self.chat_widget
                    .cancel_parked_memento_count_request(thread_id, request_id);
                return;
            }
            AppEvent::ContextAudit(context_audit::Event::CountsLoaded {
                thread_id,
                request_id,
                text,
            }) => {
                self.chat_widget
                    .finish_memento_count_request(thread_id, request_id, text);
                return;
            }
            AppEvent::ThreadUsageLoaded {
                thread_id,
                request_id,
                result,
            } => {
                self.chat_widget
                    .finish_thread_usage_refresh(thread_id, request_id, result);
            }
            _ => return,
        }
        self.chat_widget.request_redraw();
    }
}
