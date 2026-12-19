//! Pending async questions retain drafts until handled locally, answered by another client, or their turn fails.
//! Message IDs survive removal so replay cannot reopen an answered or skipped question.

use super::*;
use crate::history_cell::sanitize_user_text;
use codex_context_fragments::AnsweredQuestion;
use codex_context_fragments::ContextualUserFragment;
use codex_utils_string::take_bytes_at_char_boundary;

// Match the model-authored title budget used by AnsweredQuestion.
const MAX_RECOVERED_QUESTION_TITLE_BYTES: usize = 512;

impl AsyncQuestions {
    pub(crate) fn append(
        &mut self,
        turn_id: &str,
        message_id: &str,
        questions: &[AsyncUserInputQuestion],
    ) {
        if questions.is_empty() || !self.state.seen_ids.insert(message_id.to_string()) {
            return;
        }
        let turn_id = std::sync::Arc::<str>::from(turn_id);
        let was_empty = self.state.pending.is_empty();
        for (index, question) in questions.iter().enumerate() {
            // Match the desktop's JSON.stringify([tool name, item id, question index]).
            let question_id =
                serde_json::json!(["request_user_input_async", message_id, index]).to_string();
            if self.state.answered_ids.contains(&question_id)
                || self.state.answered_ids.contains(message_id)
            {
                continue;
            }
            // Bound work before cloning or wrapping model-authored suggestions.
            let question = AsyncUserInputQuestion {
                title: question.title.clone(),
                options: question.options.as_ref().map(|options| {
                    options
                        .iter()
                        .take(32)
                        .filter(|label| label.len() <= 512)
                        .cloned()
                        .collect()
                }),
            };
            let has_options = question
                .options
                .as_ref()
                .is_some_and(|options| !options.is_empty());
            let mut options_state = ScrollState::new();
            options_state.selected_idx = has_options.then_some(0);
            self.state.pending.push(PendingQuestion {
                turn_id: turn_id.clone(),
                message_id: message_id.into(),
                question_id,
                question,
                options_state,
                draft: ComposerDraft::default(),
            });
        }
        if was_empty {
            self.state.current_idx = 0;
            self.restore_current_draft();
        }
    }

    pub(crate) fn set_expanded(&mut self, expanded: bool) {
        self.save_current_draft();
        if !expanded {
            self.option_viewport.take();
        }
        self.expanded = expanded && !self.state.pending.is_empty();
    }

    pub(crate) fn navigate(&mut self, forward: bool) -> bool {
        let next = if forward {
            self.state.current_idx.checked_add(1)
        } else {
            self.state.current_idx.checked_sub(1)
        };
        let Some(next) = next.filter(|&index| index < self.state.pending.len()) else {
            return false;
        };
        self.save_current_draft();
        self.state.current_idx = next;
        self.restore_current_draft();
        true
    }

    pub(super) fn go_next_or_submit(&mut self) {
        self.save_current_draft();
        if !self.delivery_enabled {
            return;
        }
        let Some(answer) = self.current_answer() else {
            return;
        };
        let selected = answer
            .options_state
            .selected_idx
            .and_then(|index| answer.question.options.as_ref()?.get(index))
            .map(String::as_str)
            .unwrap_or_default();
        // Only model-authored content that has been painted may become user authorization.
        let index = self.selected_option_index().unwrap_or(0);
        if !self.focus_is_notes() && !self.option_fully_seen(index) {
            self.composer.show_footer_flash(
                "Scroll to read the entire option".into(),
                Duration::from_secs(5),
            );
            return;
        }
        let text = if self.focus_is_notes() {
            answer.draft.text_with_pending()
        } else {
            selected.to_string()
        };
        let text = text.trim();
        if text.is_empty() {
            return;
        }
        let reply = AnsweredQuestion::new(&answer.question_id, &answer.question.title, text)
            .render()
            .into_text()
            .unwrap_or_default();
        if reply.chars().count() > codex_protocol::user_input::MAX_USER_INPUT_TEXT_CHARS {
            self.composer.show_footer_flash(
                "Answer too long; shorten it before sending".into(),
                Duration::from_secs(5),
            );
        } else {
            self.submission = Some(QuestionSubmission::Submit(reply));
        }
    }

    pub(crate) fn is_answered(&self, id: &str) -> bool {
        !id.is_empty()
            && (self.state.answered_ids.contains(id)
                || serde_json::from_str::<(String, String, usize)>(id).is_ok_and(
                    |(tool, source, _)| {
                        tool == "request_user_input_async"
                            && self.state.answered_ids.contains(&source)
                    },
                ))
    }

    /// Return whether resolving these answers changed the expanded question's input target.
    pub(crate) fn resolve_answers(&mut self, question_ids: &[String]) -> bool {
        // History can arrive before live questions or before restoring local drafts.
        self.state.answered_ids.extend(question_ids.iter().cloned());
        // Older desktop replies identify the whole source message instead of one question.
        let answered = |question: &PendingQuestion| {
            question_ids.contains(&question.question_id)
                || question_ids.contains(&question.message_id)
        };
        self.remove_questions(answered)
    }

    fn remove_questions(&mut self, answered: impl Fn(&PendingQuestion) -> bool) -> bool {
        if !self.state.pending.iter().any(&answered) {
            return false;
        }
        let current_answered = self.current_answer().is_some_and(&answered);
        let displayed_answer_changed = self.expanded && current_answered;
        if current_answered {
            self.composer.flush_pending_input();
        }
        let current_idx = self
            .state
            .pending
            .iter()
            .take(self.state.current_idx)
            .filter(|question| !answered(question))
            .count();
        self.state.pending.retain(|question| !answered(question));
        self.state.current_idx = if current_idx < self.state.pending.len() {
            current_idx
        } else {
            0
        };
        self.expanded &= !self.state.pending.is_empty();
        if current_answered {
            self.restore_current_draft();
            self.composer.reset_vim_mode();
        }
        displayed_answer_changed
    }

    pub(crate) fn accept_answer(&mut self) {
        if self.state.pending.is_empty() {
            return;
        }
        self.composer.flush_pending_input();
        self.state.pending.remove(self.state.current_idx);
        if self.state.current_idx >= self.state.pending.len() {
            self.state.current_idx = 0;
        }
        self.expanded &= !self.state.pending.is_empty();
        self.restore_current_draft();
        self.composer.reset_vim_mode();
    }

    pub(crate) fn clear_pending(&mut self) {
        // Keep seen_ids so replay cannot restore questions from the previous prompt.
        self.state.pending.clear();
        self.state.current_idx = 0;
        self.expanded = false;
        self.submission = None;
        self.restore_current_draft();
        self.composer.reset_vim_mode();
    }

    pub(crate) fn mark_seen(&mut self, message_id: &str) {
        self.state.seen_ids.insert(message_id.to_owned());
    }

    pub(crate) fn has_turn(&self, turn_id: &str) -> bool {
        self.state.pending.iter().any(|q| &*q.turn_id == turn_id)
    }

    pub(crate) fn message_turn(&self, message_id: &str) -> Option<&str> {
        self.state
            .pending
            .iter()
            .find(|q| q.message_id == message_id)
            .map(|q| &*q.turn_id)
    }

    pub(crate) fn dismiss_questions(&mut self, superseded: impl Fn(&str, &str) -> bool) -> bool {
        self.remove_questions(|q| superseded(&q.turn_id, &q.message_id))
    }

    /// SEN sends each page separately. A highlighted suggestion is not a typed answer.
    pub(crate) fn turn_completed(&mut self, turn_id: &str) -> bool {
        if self
            .current_answer()
            .is_some_and(|q| &*q.turn_id == turn_id)
        {
            self.composer.cancel_history_search();
            self.composer.flush_pending_input();
        }
        // The active editor owns pending pastes. Don't snapshot their payloads just to
        // decide whether the page is empty; navigation saves the draft when needed.
        let active = self
            .current_answer()
            .filter(|q| &*q.turn_id == turn_id && self.focus_is_notes())
            .map(|q| {
                (
                    q.question_id.clone(),
                    self.composer.current_text().trim().is_empty(),
                )
            });
        self.remove_questions(|q| {
            &*q.turn_id == turn_id
                && match &active {
                    Some((id, blank)) if id == &q.question_id => *blank,
                    _ => q.draft.text.trim().is_empty(),
                }
        })
    }

    /// Recover only the failed or interrupted turn, not drafts from a previous success.
    pub(crate) fn take_pending_drafts(&mut self, turn_id: &str) -> Vec<String> {
        if self
            .current_answer()
            .is_some_and(|q| &*q.turn_id == turn_id)
        {
            self.composer.cancel_history_search();
            self.save_current_draft();
        }
        let drafts = self
            .state
            .pending
            .iter()
            .filter(|q| &*q.turn_id == turn_id)
            .filter_map(PendingQuestion::recovered_draft)
            .collect();
        self.remove_questions(|q| &*q.turn_id == turn_id);
        drafts
    }

    pub(crate) fn capture(&mut self) -> QuestionState {
        self.composer.cancel_history_search();
        self.save_current_draft();
        self.state.expanded = self.expanded;
        self.state.clone()
    }

    pub(crate) fn restore(&mut self, saved: QuestionState) {
        let incoming = std::mem::replace(&mut self.state, saved);
        let mut answered_ids = incoming.answered_ids;
        answered_ids.extend(self.state.answered_ids.iter().cloned());
        self.state.pending.extend(
            incoming
                .pending
                .into_iter()
                .filter(|question| !self.state.seen_ids.contains(&question.message_id)),
        );
        self.state.seen_ids.extend(incoming.seen_ids);
        self.expanded = self.state.expanded && !self.state.pending.is_empty();
        self.restore_current_draft();
        self.resolve_answers(&answered_ids.into_iter().collect::<Vec<_>>());
    }
}

impl PendingQuestion {
    fn recovered_draft(&self) -> Option<String> {
        let answer = self.draft.text_with_pending();
        let answer = answer.trim();
        if answer.is_empty() {
            return None;
        }

        let title = &self.question.title;
        let prefix = take_bytes_at_char_boundary(title, MAX_RECOVERED_QUESTION_TITLE_BYTES);
        let sanitized = sanitize_user_text(prefix.into());
        let mut quoted = codex_context_fragments::AnsweredQuestion::quoted_question(&sanitized);
        if prefix.len() < title.len() {
            quoted.push('…');
        }
        Some(format!("{quoted}\n\n{answer}"))
    }
}
