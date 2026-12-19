//! Connect the retained question editor to ordinary input delivery and queue navigation.
//! Only an accepted local send or queue operation consumes an asynchronous answer.

use super::*;
use crate::bottom_pane::QuestionSubmission;
use crate::tui::MouseCapture;
use codex_protocol::items::AsyncUserInputQuestion;

#[derive(Clone, Copy, PartialEq, Eq)]
enum RecoveredAnswers {
    PruneSettled,
    ReviewUnresolved,
}

impl ChatWidget {
    pub(super) fn can_show_question_editor(&self) -> bool {
        !self.blocks_direct_input
            && !self.fork_in_progress
            && self.blocked_thread_view().is_none()
            && self.bottom_pane.question_input_enabled()
    }

    pub(crate) fn mouse_capture(&self, owned_screen: bool) -> MouseCapture {
        if owned_screen
            && !self.bottom_pane.has_active_modal()
            && self
                .bottom_pane
                .questions
                .as_ref()
                .is_some_and(|q| q.expanded)
        {
            MouseCapture::Disabled
        } else {
            MouseCapture::Inherit
        }
    }

    pub(crate) fn restore_questions(&mut self, state: Option<crate::bottom_pane::QuestionState>) {
        if let Some(state) = state {
            self.bottom_pane.question_editor().restore(state);
            self.request_redraw();
        }
    }

    pub(super) fn finish_async_questions(&mut self, turn_id: &str) {
        if let Some(editor) = &mut self.bottom_pane.questions
            && editor.has_turn(turn_id)
        {
            if editor.turn_completed(turn_id) {
                self.bottom_pane.key_chord_reset_requested = true;
            }
            self.request_redraw();
        }
        self.clear_settled_question_notification(Some(turn_id));
    }

    pub(super) fn take_question_drafts(&mut self, turn_id: &str) -> Option<Vec<String>> {
        if !self.bottom_pane.questions.as_ref()?.has_turn(turn_id) {
            return None;
        }
        let drafts = self.bottom_pane.take_question_drafts(turn_id);
        self.clear_settled_question_notification(/*finished_turn*/ None);
        drafts
    }

    pub(super) fn clear_settled_question_notification(&mut self, finished_turn: Option<&str>) {
        if let Some(Notification::AsyncQuestion { message_id, .. }) = &self.pending_notification
            && self
                .bottom_pane
                .questions
                .as_ref()
                .and_then(|q| q.message_turn(message_id))
                .is_none_or(|id| Some(id) == finished_turn)
        {
            self.pending_notification = None;
        }
    }

    pub(crate) fn needs_question_answer_history(&self) -> bool {
        self.bottom_pane.has_pending_questions() || self.has_queued_question_answer()
    }

    pub(super) fn has_queued_question_answer(&self) -> bool {
        self.input_queue
            .queued_user_messages
            .iter()
            .any(|message| message.source == UserMessageSource::QuestionAnswer)
            || self
                .input_queue
                .rejected_steer_sources
                .contains(&UserMessageSource::QuestionAnswer)
    }

    /// Scan newest first. Only supersede owners we can place before an ordinary
    /// prompt: partial history can omit the owner and IDs don't define order.
    pub(crate) fn reconcile_question_history<'a>(
        &mut self,
        turns: &[Turn],
        buffered: impl DoubleEndedIterator<Item = &'a ItemCompletedNotification>,
    ) {
        let buffered = buffered
            .rev()
            .map(|event| (event.turn_id.as_str(), Some(&event.item.payload), true));
        let history = turns.iter().rev().flat_map(|turn| {
            // Include even a stub so its owner can be ordered against newer turns.
            std::iter::once((turn.id.as_str(), None, false)).chain(
                turn.item_payloads()
                    .rev()
                    .map(move |item| (turn.id.as_str(), Some(item), false)),
            )
        });
        let mut later_prompt = None;
        for (turn_id, item, buffered) in buffered.chain(history) {
            if !buffered && !self.bottom_pane.has_pending_questions() {
                break;
            }
            if buffered
                && let Some(ThreadItemPayload::AgentMessage {
                    id,
                    questions: Some(_),
                    ..
                }) = item
                && turns
                    .iter()
                    .rev()
                    .any(|t| t.id == turn_id && t.status != TurnStatus::InProgress)
            {
                self.bottom_pane.question_editor().mark_seen(id);
            }
            if !self.bottom_pane.has_pending_questions() {
                continue;
            }
            if let Some(prompt_turn) = later_prompt {
                if item.is_none() && prompt_turn != turn_id {
                    self.dismiss_questions(|owner, _| owner == turn_id);
                } else if let Some(ThreadItemPayload::AgentMessage { id, .. }) = item {
                    self.dismiss_questions(|_, message| message == id);
                }
            } else if let Some(ThreadItemPayload::UserMessage { content, .. }) = item
                && realtime::realtime_delegation_input(content).is_none()
                && crate::async_question_reply::parse_input(content).is_none()
            {
                later_prompt = Some(turn_id);
            }
        }
    }

    pub(super) fn dismiss_questions(&mut self, superseded: impl Fn(&str, &str) -> bool) {
        if let Some(editor) = &mut self.bottom_pane.questions
            && editor.dismiss_questions(superseded)
            && !self.bottom_pane.has_active_view()
        {
            self.bottom_pane.key_chord_reset_requested = true;
        }
        self.clear_settled_question_notification(/*finished_turn*/ None);
    }

    pub(crate) fn prepare_automatic_question_recovery(&mut self, turns: &[Turn]) {
        self.reconcile_question_history(turns, std::iter::empty());
        let confirmed: Vec<_> = turns
            .iter()
            .flat_map(Turn::item_payloads)
            .filter_map(|item| match item {
                ThreadItemPayload::UserMessage { content, .. } => {
                    crate::async_question_reply::parse_input(content)
                }
                _ => None,
            })
            .flatten()
            .map(|answer| answer.question_item_id)
            .collect();
        if !confirmed.is_empty() {
            self.bottom_pane
                .question_editor()
                .resolve_answers(&confirmed);
        }
        for turn in turns {
            match turn.status {
                TurnStatus::Completed => self.finish_async_questions(&turn.id),
                TurnStatus::Failed | TurnStatus::Interrupted => {
                    if let Some(drafts) = self.take_question_drafts(&turn.id) {
                        self.bottom_pane.append_question_drafts(&drafts);
                    }
                }
                TurnStatus::InProgress => {}
            }
        }
        self.input_queue.recovered_answers = self.has_queued_question_answer();
        self.prune_recovered_answers();
    }

    pub(crate) fn prune_recovered_answers(&mut self) {
        self.reconcile_recovered_answers(RecoveredAnswers::PruneSettled);
    }

    pub(crate) fn review_recovered_question_answers(&mut self) {
        if self.input_queue.recovered_answers {
            self.reconcile_recovered_answers(RecoveredAnswers::ReviewUnresolved);
        }
    }

    fn reconcile_recovered_answers(&mut self, disposition: RecoveredAnswers) {
        if !self.has_queued_question_answer() {
            self.input_queue.recovered_answers = false;
            return;
        }
        let questions = self.bottom_pane.question_editor();
        let settled = |message: &UserMessage| {
            crate::async_question_reply::parse(&message.text).is_some_and(|answers| {
                answers
                    .iter()
                    .all(|answer| questions.is_answered(&answer.question_item_id))
            })
        };
        let mut drafts = Vec::new();
        let review = disposition == RecoveredAnswers::ReviewUnresolved;
        let queue = &mut self.input_queue;
        for index in (0..queue.queued_user_messages.len()).rev() {
            let row = &queue.queued_user_messages[index];
            if row.source != UserMessageSource::QuestionAnswer
                || row.delivery != MessageDelivery::Unsent
            {
                continue;
            }
            let answered = settled(row);
            if (answered || review)
                && let Some(message) = queue.queued_user_messages.remove(index)
            {
                let history = queue.queued_user_message_history_records.remove(index);
                if !answered {
                    drafts.push(
                        user_message_for_restore(
                            message.into_user_message(),
                            &history.unwrap_or(UserMessageHistoryRecord::UserMessageText),
                        )
                        .text,
                    );
                }
            }
        }
        for index in (0..queue.rejected_steers_queue.len()).rev() {
            if queue.rejected_steer_sources.get(index) != Some(&UserMessageSource::QuestionAnswer) {
                continue;
            }
            let answered = settled(&queue.rejected_steers_queue[index]);
            if (answered || review)
                && let Some(message) = queue.rejected_steers_queue.remove(index)
            {
                let history = queue.rejected_steer_history_records.remove(index);
                queue.rejected_steer_sources.remove(index);
                if !answered {
                    drafts.push(
                        user_message_for_restore(
                            message,
                            &history.unwrap_or(UserMessageHistoryRecord::UserMessageText),
                        )
                        .text,
                    );
                }
            }
        }
        // Preserve queue order in the draft, with previously rejected steers first.
        drafts.reverse();
        self.bottom_pane.append_question_drafts(&drafts);
        self.input_queue.recovered_answers &= self.has_queued_question_answer();
        self.refresh_pending_input_preview();
    }

    pub(super) fn add_async_questions(
        &mut self,
        turn_id: &str,
        message_id: &str,
        questions: &[AsyncUserInputQuestion],
    ) {
        let previous_count = self.bottom_pane.question_editor().unanswered_count();
        self.bottom_pane
            .push_async_questions(turn_id, message_id, questions);
        let added_count = self.bottom_pane.question_editor().unanswered_count() - previous_count;
        if added_count > 0 {
            let title = match questions {
                [question] if !question.title.trim().is_empty() => {
                    truncate_text(question.title.trim(), /*max_graphemes*/ 30)
                }
                _ if added_count == 1 => "Question requested".to_string(),
                _ => format!("{added_count} questions requested"),
            };
            self.notify(Notification::AsyncQuestion {
                title,
                message_id: message_id.to_owned(),
            });
        }
        self.refresh_pending_input_preview();
    }

    pub(super) fn handle_question_key(&mut self, key: KeyEvent) -> bool {
        if self.bottom_pane.has_active_view() || !self.bottom_pane.has_pending_questions() {
            return false;
        }
        if key.kind == KeyEventKind::Release {
            return self
                .bottom_pane
                .questions
                .as_ref()
                .is_some_and(|q| q.expanded);
        }
        let expanded = self
            .bottom_pane
            .questions
            .as_ref()
            .is_some_and(|q| q.expanded);
        let editing = expanded
            && self
                .bottom_pane
                .questions
                .as_ref()
                .is_some_and(|q| q.handles_key_as_editing(key));
        let forward = self.chat_keymap.edit_queued_message.is_pressed(key);
        let backward = self.chat_keymap.prompt_stack_back.is_pressed(key);
        if key.kind == KeyEventKind::Press && !editing && (forward || backward) {
            // The answer binding doubles as queue recall. A blocked question
            // still owns the key; recalling here would overwrite the hidden draft.
            if forward && !self.can_show_question_editor() {
                return true;
            }
            if let Some(questions) = self.bottom_pane.questions.as_mut().filter(|q| q.expanded) {
                if questions.navigate(forward) {
                    self.request_redraw();
                    return true;
                }
                if backward {
                    questions.set_expanded(/*expanded*/ false);
                    self.request_redraw();
                    return true;
                }
            } else if forward
                && self.bottom_pane.no_modal_or_popup_active()
                && let Some(questions) = self.bottom_pane.questions.as_mut()
            {
                questions.set_expanded(/*expanded*/ true);
                self.request_redraw();
                return true;
            }
            if expanded
                && forward
                && !self.blocks_direct_input
                && let Some(composer) = self.pop_latest_queued_composer_state()
            {
                if let Some(questions) = &mut self.bottom_pane.questions {
                    questions.set_expanded(/*expanded*/ false);
                }
                self.restore_composer_state(composer);
                self.refresh_pending_input_preview();
                self.request_redraw();
                return true;
            }
            return expanded;
        }
        if !expanded {
            return false;
        }
        if key.code == KeyCode::Esc && self.local_settings.tui.question_esc_back && !editing {
            if let Some(questions) = &mut self.bottom_pane.questions {
                questions.set_expanded(/*expanded*/ false);
            }
        } else if key_hint::ctrl(KeyCode::Char('c')).is_press(key) {
            self.on_ctrl_c();
        } else {
            let interrupting = !editing && self.chat_keymap.interrupt_turn.is_pressed(key);
            self.bottom_pane.handle_key_event(key);
            if interrupting {
                self.pause_active_goal_for_interrupt();
            }
            let submission = self
                .bottom_pane
                .questions
                .as_mut()
                .and_then(|q| q.submission.take());
            if let Some(submission) = submission {
                let (text, queued) = match submission {
                    QuestionSubmission::Submit(text) => (text, false),
                    QuestionSubmission::Queue(text) => (text, true),
                };
                if self.blocks_direct_input {
                    self.add_error_message(PARENT_OWNED_INPUT_MESSAGE.to_string());
                    return true;
                }
                if self.has_misalignment_policy_violation() {
                    return true;
                }
                let main = self.bottom_pane.composer_draft_snapshot();
                let accepted = if queued
                    || self.thread_stream_disconnected
                    || self.input_queue.submissions_paused()
                    || (self.is_plan_streaming_in_tui()
                        && !self.turn_lifecycle.is_persistent_turn())
                    || self.input_queue.user_turn_pending_start
                        && !self.turn_lifecycle.agent_turn_running
                    || self.only_user_shell_commands_running()
                {
                    self.queue_user_message_with_options_and_source(
                        UserMessage::from(text),
                        QueuedInputAction::Plain,
                        Vec::new(),
                        UserMessageSource::QuestionAnswer,
                    )
                } else {
                    self.submit_user_message_with_history_and_shell_escape_policy(
                        UserMessage::from(text),
                        UserMessageHistoryRecord::UserMessageText,
                        ShellEscapePolicy::Disallow,
                        UserMessageSource::QuestionAnswer,
                    )
                    .0
                };
                if accepted {
                    self.input_queue.recovered_answers |= self.thread_stream_disconnected;
                    if let Some(questions) = &mut self.bottom_pane.questions {
                        questions.accept_answer();
                    }
                    self.clear_settled_question_notification(/*finished_turn*/ None);
                } else if self.bottom_pane.composer_draft_snapshot() != main {
                    self.restore_composer_state(ThreadComposerState {
                        cursor: Some(main.cursor),
                        quotes: main.quotes,
                        quote_comments: main.quote_comments,
                        text: main.text,
                        command_prefix: main.command_prefix.unwrap_or_default(),
                        disconnected_command: None,
                        text_elements: main.text_elements,
                        local_images: main.local_images,
                        remote_image_urls: main.remote_image_urls,
                        mention_bindings: main.mention_bindings,
                        pending_pastes: main.pending_pastes,
                    });
                }
            }
        }
        self.request_redraw();
        true
    }
}
