//! Thread replay rendering for `ChatWidget`.
//!
//! This module rehydrates turns and items into transcript state while avoiding
//! live-only side effects. An in-progress snapshot does not carry reasoning completion
//! state: keep its trailing reasoning provisional until live events identify the next item.

use super::*;
use crate::exec_cell::CompactCommandOutputs;

/// A completed snapshot command without a live-process or queued-input side effect.
fn replay_completed_command_directly(item: &ThreadItemPayload) -> bool {
    matches!(
        item,
        ThreadItemPayload::CommandExecution {
            source: ExecCommandSource::Agent | ExecCommandSource::UnifiedExecStartup,
            status: codex_app_server_protocol::CommandExecutionStatus::Completed
                | codex_app_server_protocol::CommandExecutionStatus::Failed,
            ..
        }
    )
}

/// Widget state that accompanies an unchanged, fully settled transcript. The
/// active cell, pending review and stream owners must never cross this boundary.
pub(crate) struct ParkedReplayState {
    pub(crate) show_raw_agent_reasoning: bool,
    transcript: Box<super::transcript::TranscriptState>,
    token_info: Option<TokenUsageInfo>,
    last_turn_id: Option<String>,
    has_turn_history: bool,
    startup_complete: bool,
    model_metadata_warnings: HashSet<String>,
    mcp_startup_last_diagnostics: HashMap<(String, Option<String>), McpStartupStatus>,
}

/// Validated handoff from a parked companion to the new editor.
pub(crate) struct ParkedReplay {
    state: ParkedReplayState,
    rendered_completion_turn_ids: std::collections::HashMap<String, bool>,
    generated_images: crate::history_cell::PendingGeneratedImages,
    last_completed_agent_message: Option<(String, String)>,
    prompts: Vec<HistoryEntry>,
}

impl ParkedReplay {
    pub(crate) fn new(
        state: ParkedReplayState,
        display: &mut crate::app_event::CapturedSideDisplay,
        prompts: Vec<HistoryEntry>,
    ) -> Self {
        Self {
            state,
            rendered_completion_turn_ids: std::mem::take(&mut display.rendered_completion_turn_ids),
            generated_images: std::mem::take(&mut display.generated_images),
            last_completed_agent_message: display.last_completed_agent_message.take(),
            prompts,
        }
    }
}

impl ChatWidget {
    pub(crate) fn take_parked_replay_state(&mut self) -> Result<ParkedReplayState, &'static str> {
        // Copy sources already live in the transcript. Do not retain oversized
        // duplicate replies solely to save a future cold replay.
        const MAX_PARKED_COPY_BYTES: usize = 64 * 1024;
        let copy_bytes = self
            .transcript
            .last_agent_source
            .as_ref()
            .map_or(0, String::len)
            + self
                .transcript
                .last_agent_markdown
                .as_ref()
                .map_or(0, String::len);
        if copy_bytes > MAX_PARKED_COPY_BYTES
            || self.is_read_only_view()
            || self.is_user_turn_pending_or_running()
            || self.review.is_review_mode
            || self.current_goal_status.is_some()
            || self.mcp_startup_status.is_some()
            || self.has_active_modal()
            || self.realtime_conversation_is_running()
            || self.stream_controller.is_some()
            || self.plan_stream_controller.is_some()
            || self.transcript.active_cell.is_some()
            || self.transcript.replayed_cloud_text.is_some()
            || !self.transcript.pending_command_rows.is_empty()
            || !self.transcript.native_calls.is_empty()
            || !self.transcript.dynamic_calls.is_empty()
            || self.has_misalignment_policy_violation()
        {
            return Err("unsettled_widget");
        }
        Ok(ParkedReplayState {
            show_raw_agent_reasoning: self.config.show_raw_agent_reasoning,
            transcript: Box::new(std::mem::take(&mut self.transcript)),
            token_info: self.token_info.take(),
            last_turn_id: self.turn_lifecycle.last_turn_id.take(),
            has_turn_history: self.turn_lifecycle.has_turn_history,
            startup_complete: self.warning_display_state.startup_complete,
            model_metadata_warnings: std::mem::take(
                &mut self.warning_display_state.fallback_model_metadata_slugs,
            ),
            mcp_startup_last_diagnostics: std::mem::take(&mut self.mcp_startup_last_diagnostics),
        })
    }

    pub(crate) fn restore_parked_replay_state(&mut self, replay: ParkedReplay) {
        let ParkedReplay {
            state,
            rendered_completion_turn_ids,
            generated_images,
            last_completed_agent_message,
            prompts,
        } = replay;
        self.transcript = *state.transcript;
        self.transcript.last_completed_agent_message = last_completed_agent_message;
        self.turn_lifecycle.rendered_completion_turn_ids = rendered_completion_turn_ids;
        self.turn_lifecycle.generated_images = generated_images;
        self.turn_lifecycle.last_turn_id = state.last_turn_id;
        self.turn_lifecycle.has_turn_history = state.has_turn_history;
        self.warning_display_state.startup_complete = state.startup_complete;
        self.warning_display_state.fallback_model_metadata_slugs = state.model_metadata_warnings;
        self.mcp_startup_last_diagnostics = state.mcp_startup_last_diagnostics;
        if let Some(info) = state.token_info {
            self.set_token_info(Some(info));
        }
        self.bottom_pane.dismiss_composer_sparkle();
        for prompt in prompts {
            self.bottom_pane
                .record_replayed_user_message_history(prompt);
        }
    }

    /// Only skip projection for settled items whose replay has no other widget side effects.
    pub(crate) fn parked_replay_prompts(turns: &[Turn]) -> Result<Vec<HistoryEntry>, &'static str> {
        let mut prompts = Vec::new();
        for turn in turns {
            // The cold path skips terminal turns outside the loaded item window.
            if matches!(turn.status, TurnStatus::Completed | TurnStatus::Interrupted)
                && turn.items_view == codex_app_server_protocol::TurnItemsView::NotLoaded
                && turn.items.is_empty()
            {
                continue;
            }
            if turn.status != TurnStatus::Completed || turn.error.is_some() {
                return Err("unsettled_history_turn");
            }
            for item in turn.item_payloads() {
                match item {
                    ThreadItemPayload::UserMessage { content, .. }
                        if realtime::realtime_delegation_input(content).is_none()
                            && crate::async_question_reply::parse_input(content).is_none() =>
                    {
                        let display = Self::user_message_display_from_inputs(content);
                        prompts.push(HistoryEntry {
                            mention_bindings: mention_bindings_from_user_inputs(
                                content,
                                &display.message,
                            ),
                            text: display.message,
                            text_elements: display.text_elements,
                            local_image_paths: display.local_images,
                            remote_image_urls: display.remote_image_urls,
                            pending_pastes: Vec::new(),
                        });
                    }
                    ThreadItemPayload::AgentMessage {
                        questions: None, ..
                    }
                    | ThreadItemPayload::Reasoning { .. }
                    | ThreadItemPayload::FileChange {
                        status: codex_app_server_protocol::PatchApplyStatus::Completed,
                        ..
                    }
                    // Agent and startup completions only emit history. A settled interaction
                    // has no replayed process start; live background processes are re-queried
                    // after either replay path. UserShell can advance the queued input.
                    | ThreadItemPayload::CommandExecution {
                        source: ExecCommandSource::Agent
                            | ExecCommandSource::UnifiedExecStartup
                            | ExecCommandSource::UnifiedExecInteraction,
                        status: codex_app_server_protocol::CommandExecutionStatus::Completed,
                        ..
                    } => {}
                    ThreadItemPayload::CommandExecution { .. } => return Err("unsupported_command_history"),
                    ThreadItemPayload::UserMessage { .. } => return Err("special_user_history"),
                    _ => return Err("unsupported_history_item"),
                }
            }
        }
        Ok(prompts)
    }

    pub(crate) fn has_rendered_cloud_text(&self, turn_id: &str, item_id: &str) -> bool {
        self.transcript.has_replayed_cloud_text(turn_id, item_id)
    }

    /// Record replies newest-to-oldest before the loaded response window, without replay effects.
    pub(crate) fn remember_older_cloud_reply(
        &mut self,
        turn_id: &str,
        entry: &codex_app_server_protocol::ThreadItem,
        status: &TurnStatus,
    ) -> Option<(String, String)> {
        let key = (turn_id.to_owned(), entry.id().to_owned());
        if self.transcript.has_replayed_cloud_text(turn_id, entry.id()) {
            return None;
        }
        let seen = self.transcript.replayed_cloud_text.as_mut()?;
        self.transcript.older_response_order -= 1;
        let position = self.transcript.older_response_order;
        let finished = entry.completed_at_ms.is_some()
            || (entry.started_at_ms.is_none() && *status != TurnStatus::InProgress);
        if finished {
            if self.transcript.last_agent_source.is_none()
                && let ThreadItemPayload::AgentMessage { text, .. } = &entry.payload
            {
                let parsed = parse_assistant_markdown(text, self.config.cwd.as_path());
                if !parsed.visible_markdown.trim().is_empty() {
                    let committed = self.transcript.committed_turn_response.take();
                    self.transcript
                        .record_agent_markdown(parsed.visible_markdown, text.clone());
                    self.transcript.historical_copy_order = Some(position);
                    self.transcript.last_agent_copy_item = Some(key);
                    if self.last_turn_id() != Some(turn_id) {
                        self.transcript.committed_turn_response = committed;
                    } else if let Some((order, _)) = &mut self.transcript.committed_turn_response {
                        *order = position;
                    }
                }
            }
            return None;
        }
        seen.entry(turn_id.to_owned())
            .or_default()
            .insert(entry.id().to_owned(), (false, position));
        Some(key)
    }

    /// Restores the active typed reasoning item after a thread switch or session refresh.
    /// Its completion carries the full summary if the bounded event buffer lost earlier deltas.
    pub(crate) fn restore_active_reasoning_item(
        &mut self,
        started: codex_app_server_protocol::ItemStartedNotification,
        parts: Option<(Vec<String>, Vec<String>)>,
    ) {
        let turn_id = started.turn_id;
        let ThreadItemPayload::Reasoning {
            id,
            summary,
            content,
        } = started.item.payload
        else {
            return;
        };
        self.remember_typed_reasoning_item(turn_id, &id);
        self.on_reasoning_item_started(id);
        self.replace_reasoning_parts(summary, content);
        if let Some((summary, content)) = parts {
            self.replace_reasoning_parts(summary, content);
        }
    }

    /// The first reasoning update after resume can arrive without an item/started event.
    /// Returns false for unrelated reasoning while waiting for the resumed turn's first update.
    pub(super) fn recover_resumed_reasoning(&mut self, notification: &ServerNotification) -> bool {
        let Some(resumed_turn_id) = self.status_state.reasoning_resume_turn_id.clone() else {
            return true;
        };
        let (turn_id, item_id) = match notification {
            ServerNotification::ReasoningSummaryTextDelta(delta) => {
                (&delta.turn_id, &delta.item_id)
            }
            ServerNotification::ReasoningTextDelta(delta) => (&delta.turn_id, &delta.item_id),
            ServerNotification::ReasoningSummaryPartAdded(part) => (&part.turn_id, &part.item_id),
            ServerNotification::ItemCompleted(
                codex_app_server_protocol::ItemCompletedNotification {
                    turn_id,
                    item:
                        codex_app_server_protocol::ThreadItem {
                            payload: ThreadItemPayload::Reasoning { id, .. },
                            ..
                        },
                    ..
                },
            ) => (turn_id, id),
            ServerNotification::ItemStarted(item)
                if resumed_turn_id == item.turn_id
                    && !matches!(item.item.payload, ThreadItemPayload::UserMessage { .. })
                    && self.status_state.reasoning_item_id.as_deref() != Some(item.item.id()) =>
            {
                // A new item closes a trailing snapshot that was already complete at resume.
                self.on_agent_reasoning_final();
                return true;
            }
            _ => return true,
        };
        if resumed_turn_id != *turn_id
            || self.is_realtime_delegated_reasoning_item(turn_id, item_id)
        {
            return false;
        }
        self.restore_active_reasoning_item(
            codex_app_server_protocol::ItemStartedNotification::new(
                self.thread_id.map(|id| id.to_string()).unwrap_or_default(),
                turn_id.clone(),
                ThreadItemPayload::Reasoning {
                    id: item_id.clone(),
                    summary: Vec::new(),
                    content: Vec::new(),
                },
                /*started_at_ms*/ 0,
            ),
            /*parts*/ None,
        );
        true
    }

    /// Flush prior activity before live or replayed assistant text.
    pub(super) fn prepare_assistant_message(&mut self) {
        self.flush_unified_exec_wait_streak();
        self.flush_active_cell();
    }

    pub(crate) fn replay_idle_recovery(
        &mut self,
        mut turns: Vec<Turn>,
        latest: Option<&str>,
        seen: &std::collections::HashSet<String>,
        corrected: &std::collections::HashSet<String>,
    ) {
        // The store snapshot already filters private items. Replay new items and corrections
        // without repeating the completion (or interruption) of a turn the user already saw.
        if let Some(last) = turns.iter().position(|t| Some(t.id.as_str()) == latest) {
            for (index, turn) in turns.drain(..=last).enumerate() {
                for entry in turn.items {
                    if corrected.contains(entry.id())
                        || (index == last && !seen.contains(entry.id()))
                    {
                        self.transcript.recording_finished_cloud_text =
                            entry.completed_at_ms.is_some() || entry.started_at_ms.is_none();
                        if matches!(&entry.payload, ThreadItemPayload::UserMessage { .. }) {
                            // A started user item was not rendered. Use receipt reconciliation
                            // so an optimistic local submission still appears only once.
                            self.handle_thread_item(
                                entry.payload,
                                turn.id.clone(),
                                ThreadItemRenderSource::Live,
                            );
                        } else {
                            self.replay_thread_item(
                                entry.payload,
                                turn.id.clone(),
                                ReplayKind::ThreadSnapshot,
                            );
                        }
                        self.transcript.recording_finished_cloud_text = false;
                    }
                }
            }
        }
        self.replay_thread_turns(turns, ReplayKind::ThreadSnapshot);
    }

    pub(crate) fn replay_backend_thread_turns(
        &mut self,
        turns: Vec<Turn>,
        replay_kind: ReplayKind,
        target: &crate::AppServerTarget,
    ) {
        self.replay_backend_turns_with_outputs(
            turns,
            replay_kind,
            target,
            &CompactCommandOutputs::new(),
        );
    }

    pub(crate) fn replay_backend_turns_with_outputs(
        &mut self,
        turns: Vec<Turn>,
        replay_kind: ReplayKind,
        target: &crate::AppServerTarget,
        outputs: &CompactCommandOutputs,
    ) {
        self.transcript.replayed_cloud_text =
            matches!(target, crate::AppServerTarget::Cloud).then(std::collections::HashMap::new);
        self.replay_turns_with_outputs(turns, replay_kind, outputs);
    }

    /// Replay a subset of initial events into the UI to seed the transcript when
    /// resuming an existing session. This approximates the live event flow and
    /// is intentionally conservative: only safe-to-replay items are rendered to
    /// avoid triggering side effects. Event ids are passed as `None` to
    /// distinguish replayed events from live ones.
    pub(crate) fn replay_thread_turns(&mut self, turns: Vec<Turn>, replay_kind: ReplayKind) {
        self.replay_turns_with_outputs(turns, replay_kind, &CompactCommandOutputs::new());
    }

    fn replay_turns_with_outputs(
        &mut self,
        turns: Vec<Turn>,
        replay_kind: ReplayKind,
        outputs: &CompactCommandOutputs,
    ) {
        self.turn_lifecycle.has_turn_history |= !turns.is_empty();
        if !turns.is_empty() || matches!(replay_kind, ReplayKind::ThreadSnapshot) {
            self.bottom_pane.dismiss_composer_sparkle();
        }
        if matches!(replay_kind, ReplayKind::ThreadSnapshot) && !turns.is_empty() {
            self.warning_display_state.startup_complete = true;
        }
        let latest_turn_id = turns.last().map(|turn| turn.id.clone());
        let hidden_nested_review_turns = std::iter::once(/*value*/ false)
            .chain(turns.windows(/*size*/ 2).map(|turns| {
                crate::app_backtrack::is_hidden_nested_review_turn(&turns[0], &turns[1])
            }))
            .collect::<Vec<_>>();
        for (turn, hidden_nested_review_turn) in turns.into_iter().zip(hidden_nested_review_turns) {
            self.restore_realtime_transcripts_before_turn(&turn.id);
            // Defer terminal transcript rows until their page loads. Active
            // turns must restore their lifecycle even before any items are available.
            if matches!(turn.status, TurnStatus::Completed | TurnStatus::Interrupted)
                && turn.items_view == codex_app_server_protocol::TurnItemsView::NotLoaded
                && turn.items.is_empty()
            {
                continue;
            }
            let Turn {
                id: turn_id,
                client_turn_id,
                root_turn_id,
                token_usage,
                items,
                status,
                mut error,
                started_at,
                completed_at,
                duration_ms,
                ..
            } = turn;
            let delegated = items.iter().any(|item| {
                matches!(&item.payload, ThreadItemPayload::UserMessage { content, .. }
                    if realtime::realtime_delegation_input(content).is_some())
            });
            if matches!(status, TurnStatus::InProgress) {
                if delegated {
                    self.remember_realtime_delegated_reasoning_turn(&turn_id);
                }
                self.warning_display_state.startup_complete = true;
                self.turn_lifecycle.last_turn_id = Some(turn_id.clone());
                self.last_non_retry_error = None;
                self.on_replayed_task_started(started_at);
                self.turn_lifecycle.running_from_history = true;
            }
            let trailing_reasoning_id = (status == TurnStatus::InProgress)
                .then(|| items.last())
                .flatten()
                .and_then(|item| match &item.payload {
                    ThreadItemPayload::Reasoning { id, .. } => Some(id.clone()),
                    _ => None,
                });
            if status != TurnStatus::InProgress {
                self.app_event_tx.send(AppEvent::InsertHistoryCell(Box::new(
                    history_cell::TurnActivityBoundary::Begin(turn_id.clone()),
                )));
            }
            let mut replaying_delegation = false;
            let command_outputs = outputs.get(&turn_id);
            for entry in items {
                let mut item = entry.payload;
                if matches!(&item, ThreadItemPayload::UserMessage { content, .. }
                    if realtime::realtime_delegation_input(content).is_some())
                {
                    replaying_delegation = true;
                }
                // Voice can steer a typed turn already in progress. Its earlier
                // commentary and reasoning still belong to the typed request.
                if replaying_delegation && realtime::is_private_realtime_agent_item(&item) {
                    continue;
                }
                if hidden_nested_review_turn
                    && matches!(item, ThreadItemPayload::UserMessage { .. })
                {
                    continue;
                }
                // Full resumes carry the streamed prefix instead of a separate item/started.
                // Seed the corresponding stream instead of committing a partial reply.
                if status == TurnStatus::InProgress
                    && self.transcript.replayed_cloud_text.is_none()
                    && let Some(started_at_ms) = entry.started_at_ms
                    && entry.completed_at_ms.is_none()
                    && matches!(
                        item,
                        ThreadItemPayload::AgentMessage { .. } | ThreadItemPayload::Plan { .. }
                    )
                {
                    self.handle_item_started_notification(
                        ItemStartedNotification::new(
                            self.thread_id.map(|id| id.to_string()).unwrap_or_default(),
                            turn_id.clone(),
                            item,
                            started_at_ms,
                        ),
                        Some(replay_kind),
                    );
                    continue;
                }
                if status == TurnStatus::InProgress
                    && let ThreadItemPayload::Sleep(sleep) = &item
                {
                    if entry.started_at_ms.is_some() && entry.completed_at_ms.is_none() {
                        self.turn_lifecycle.sleep_item_id = Some(sleep.id.clone());
                    } else if self.turn_lifecycle.sleep_item_id.as_ref() == Some(&sleep.id) {
                        self.turn_lifecycle.sleep_item_id = None;
                    }
                }
                if self.thread_stream_disconnected
                    && (entry.completed_at_ms.is_some() || entry.started_at_ms.is_none())
                    && status == TurnStatus::InProgress
                    && let ThreadItemPayload::AgentMessage {
                        id,
                        questions: Some(questions),
                        ..
                    } = &item
                {
                    self.bottom_pane.push_async_questions(id, questions);
                }
                if trailing_reasoning_id.as_deref() == Some(item.id())
                    && let ThreadItemPayload::Reasoning {
                        id,
                        summary,
                        content,
                    } = item
                {
                    self.restore_active_reasoning_item(
                        codex_app_server_protocol::ItemStartedNotification::new(
                            self.thread_id.map(|id| id.to_string()).unwrap_or_default(),
                            turn_id.clone(),
                            ThreadItemPayload::Reasoning {
                                id,
                                summary: Vec::new(),
                                content: Vec::new(),
                            },
                            /*started_at_ms*/ 0,
                        ),
                        Some((summary, content)),
                    );
                } else {
                    // Item and turn pages can reflect different points in time.
                    self.transcript.recording_finished_cloud_text = entry.completed_at_ms.is_some()
                        || (entry.started_at_ms.is_none() && status != TurnStatus::InProgress);
                    if let Some(data) = command_outputs.and_then(|outputs| outputs.get(item.id())) {
                        if replay_completed_command_directly(&item) {
                            // The same completed command handler can share the compressed bytes
                            // with the event store. Expanded history decodes it only as needed.
                            self.complete_command_with_output(item, Some(data.clone()));
                            self.transcript.recording_finished_cloud_text = false;
                            continue;
                        }
                        if let ThreadItemPayload::CommandExecution {
                            aggregated_output, ..
                        } = &mut item
                            && aggregated_output.is_none()
                        {
                            *aggregated_output = Some(std::sync::Arc::new(data.decompress()));
                        }
                    }
                    self.replay_thread_item(item, turn_id.clone(), replay_kind);
                    self.transcript.recording_finished_cloud_text = false;
                }
            }
            let status = if hidden_nested_review_turn {
                TurnStatus::Completed
            } else {
                status
            };
            // A crash can leave a review start in history without the corresponding exit.
            if status == TurnStatus::Interrupted {
                self.reset_review_mode();
            }
            if status == TurnStatus::InProgress {
                self.status_state.reasoning_resume_turn_id = Some(turn_id.clone());
            }
            // A resolved historical precaution must not clear the restored draft or input queue.
            if Some(&turn_id) != latest_turn_id.as_ref()
                && error.as_ref().is_some_and(|error| {
                    error.codex_error_info
                        == Some(AppServerCodexErrorInfo::MisalignmentPolicyViolation)
                })
            {
                error = None;
            }
            if hidden_nested_review_turn {
                self.turn_lifecycle
                    .rendered_completion_turn_ids
                    .insert(turn_id.clone(), /*v*/ true);
            }
            if matches!(
                status,
                TurnStatus::Completed | TurnStatus::Interrupted | TurnStatus::Failed
            ) {
                self.handle_turn_completed_notification(
                    TurnCompletedNotification {
                        thread_id: self.thread_id.map(|id| id.to_string()).unwrap_or_default(),
                        turn: Turn {
                            id: turn_id,
                            client_turn_id,
                            root_turn_id,
                            items_view: codex_app_server_protocol::TurnItemsView::NotLoaded,
                            token_usage,
                            items: Vec::new(),
                            status,
                            error,
                            started_at,
                            completed_at,
                            duration_ms,
                        },
                    },
                    Some(replay_kind),
                );
            }
        }
    }

    pub(crate) fn replay_thread_item(
        &mut self,
        item: ThreadItemPayload,
        turn_id: String,
        replay_kind: ReplayKind,
    ) {
        match item {
            // Snapshots contain the completed item, without the live start that renders its diff.
            ThreadItemPayload::FileChange {
                changes,
                status: codex_app_server_protocol::PatchApplyStatus::Completed,
                ..
            } => {
                if !changes.is_empty() {
                    self.on_patch_apply_begin(file_update_changes_to_display(changes));
                }
            }
            item => {
                self.handle_thread_item(item, turn_id, ThreadItemRenderSource::Replay(replay_kind));
            }
        }
    }

    pub(super) fn handle_thread_item(
        &mut self,
        item: ThreadItemPayload,
        turn_id: String,
        render_source: ThreadItemRenderSource,
    ) {
        let from_replay = render_source.is_replay();
        let replay_kind = render_source.replay_kind();
        match item {
            ThreadItemPayload::UserMessage {
                id,
                content,
                client_id,
            } => {
                if !from_replay && let Some(seen) = &mut self.transcript.replayed_cloud_text {
                    seen.entry(turn_id.clone())
                        .or_default()
                        .insert(id, (true, 0));
                }
                let held = !from_replay && self.input_queue.recovered_answers;
                if let Some(replies) = crate::async_question_reply::parse_input(&content) {
                    let ids = replies
                        .into_iter()
                        .map(|reply| reply.question_item_id)
                        .collect::<Vec<_>>();
                    let displayed_answer_changed =
                        self.bottom_pane.question_editor().resolve_answers(&ids);
                    if held {
                        self.prune_recovered_answers();
                    }
                    if displayed_answer_changed && !self.bottom_pane.has_active_view() {
                        self.bottom_pane.key_chord_reset_requested = true;
                    }
                    self.refresh_pending_input_preview();
                    self.request_redraw();
                }
                self.on_committed_user_message(
                    &content,
                    client_id.as_deref(),
                    from_replay,
                    &turn_id,
                );
                if held && !self.input_queue.recovered_answers {
                    self.maybe_send_next_queued_input();
                }
            }
            ThreadItemPayload::AgentMessage {
                id,
                text,
                phase,
                memory_citation,
                delivery,
                questions,
                ..
            } => {
                if self.complete_realtime_delegated_agent_item(
                    &turn_id,
                    &ThreadItemPayload::AgentMessage {
                        moderation: None,
                        id: id.clone(),
                        text: text.clone(),
                        phase: phase.clone(),
                        memory_citation: memory_citation.clone(),
                        delivery,
                        questions: questions.clone(),
                    },
                    from_replay,
                ) {
                    return;
                }
                self.on_agent_message_item_completed(
                    AgentMessageItem {
                        moderation: None,
                        id,
                        content: vec![AgentMessageContent::Text { text }],
                        phase,
                        memory_citation: memory_citation.map(|citation| {
                            codex_protocol::memory_citation::MemoryCitation {
                                entries: citation
                                    .entries
                                    .into_iter()
                                    .map(|entry| {
                                        codex_protocol::memory_citation::MemoryCitationEntry {
                                            path: entry.path,
                                            line_start: entry.line_start,
                                            line_end: entry.line_end,
                                            note: entry.note,
                                        }
                                    })
                                    .collect(),
                                rollout_ids: citation.thread_ids,
                            }
                        }),
                        delivery,
                        questions,
                    },
                    &turn_id,
                    from_replay,
                );
            }
            ThreadItemPayload::Plan { text, .. } => self.on_plan_item_completed(text),
            ThreadItemPayload::Reasoning {
                id,
                summary,
                content,
            } => {
                if from_replay {
                    self.on_reasoning_item_started(id);
                }
                self.replace_reasoning_parts(summary, content);
                self.on_agent_reasoning_final();
            }
            item @ ThreadItemPayload::CommandExecution {
                status: codex_app_server_protocol::CommandExecutionStatus::InProgress,
                ..
            } => self.on_command_execution_started(item, render_source),
            item @ ThreadItemPayload::CommandExecution { .. }
                if from_replay && replay_completed_command_directly(&item) =>
            {
                self.handle_command_execution_completed_now(item)
            }
            item @ ThreadItemPayload::CommandExecution { .. } => {
                self.on_command_execution_completed(item)
            }
            ThreadItemPayload::FileChange {
                status: codex_app_server_protocol::PatchApplyStatus::InProgress,
                ..
            } => {}
            item @ ThreadItemPayload::FileChange { .. } => self.on_file_change_completed(item),
            item @ ThreadItemPayload::McpToolCall {
                status: codex_app_server_protocol::McpToolCallStatus::InProgress,
                ..
            } => self.on_mcp_tool_call_started(item),
            item @ ThreadItemPayload::McpToolCall { .. } => self.on_mcp_tool_call_completed(item),
            ThreadItemPayload::WebSearch(item) => {
                self.on_web_search_end(
                    item.id,
                    item.query,
                    item.action
                        .unwrap_or(codex_app_server_protocol::WebSearchAction::Other),
                );
            }
            ThreadItemPayload::ImageView { id, path } => {
                self.on_view_image_tool_call(id, path);
            }
            ThreadItemPayload::ImageGeneration(item) => {
                self.on_image_generation_end(&turn_id, item);
            }
            ThreadItemPayload::EnteredReviewMode { review, .. } => {
                if from_replay {
                    self.enter_review_mode_with_hint(review, /*from_replay*/ true);
                }
            }
            ThreadItemPayload::ExitedReviewMode { .. } => {
                self.exit_review_mode_after_item();
            }
            ThreadItemPayload::ContextCompaction { id } => {
                self.on_context_compaction_completed(&id, from_replay);
            }
            ThreadItemPayload::FunctionCallOutput {
                name,
                namespace,
                output,
                ..
            } => {
                if let Some((source_thread_id, prompt)) =
                    crate::dynamic_tools::parse_delegated_tool_output(
                        &name,
                        namespace.as_deref(),
                        &output,
                    )
                {
                    self.add_to_history(history_cell::DelegatedMessageCell::new(
                        &source_thread_id,
                        prompt,
                    ));
                }
            }
            ThreadItemPayload::HookPrompt { .. } => {
                // A Stop hook continued the turn after the final answer hid the status row.
                if self.turn_lifecycle.agent_turn_running
                    && self.last_turn_id() == Some(turn_id.as_str())
                {
                    self.bottom_pane.ensure_status_indicator();
                }
            }
            ThreadItemPayload::CollabAgentToolCall {
                id,
                tool,
                status,
                sender_thread_id,
                receiver_thread_ids,
                prompt,
                model,
                reasoning_effort,
                agents_states,
            } => self.on_collab_agent_tool_call(ThreadItemPayload::CollabAgentToolCall {
                id,
                tool,
                status,
                sender_thread_id,
                receiver_thread_ids,
                prompt,
                model,
                reasoning_effort,
                agents_states,
            }),
            item @ ThreadItemPayload::InterAgentMessage { .. } => {
                if self.show_interagent_communication
                    && let Some(cell) = multi_agents::communication_history_cell(
                        &item,
                        &self.config.cwd,
                        self.thread_id
                            .and_then(|id| self.collab_agent_metadata.get(&id))
                            .and_then(|metadata| metadata.agent_role.as_deref()),
                    )
                {
                    self.on_collab_event(cell);
                }
            }
            item @ ThreadItemPayload::SubAgentActivity { .. } => self.on_sub_agent_activity(item),
            item @ ThreadItemPayload::DynamicToolCall { .. } => self.on_dynamic_tool_item(item),
            ThreadItemPayload::Sleep(_) => {}
        }

        if matches!(replay_kind, Some(ReplayKind::ThreadSnapshot)) && turn_id.is_empty() {
            self.request_redraw();
        }
    }
}
