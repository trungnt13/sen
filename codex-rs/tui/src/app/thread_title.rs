//! Structured-output schema and normalization for generated TUI thread titles.
//!
//! Automatic titles use the first prompt as a fallback.
//! A saved side chat may also replace the name it inherited at fork. Editable
//! suggestions use two recent exchanges and the current name. Manual renames
//! cancel pending requests so stale results cannot affect newer ones.

use super::App;
use super::thread_events::ThreadBufferedEvent;
use crate::app_event::AppEvent;
use crate::app_event::ThreadTitleDestination;
use crate::app_server_session::AppServerSession;
use crate::temporary_structured_request::TemporaryStructuredThreadOptions;
use crate::temporary_structured_request::TemporaryThreadKind;
use crate::temporary_structured_request::run_temporary_structured_turn;
use crate::temporary_structured_request::start_temporary_thread;
use crate::temporary_structured_request::unsubscribe_temporary_thread;
use codex_app_server_client::AppServerRequestHandle;
use codex_app_server_protocol::ServerNotification;
use codex_app_server_protocol::ThreadItemPayload;
use codex_app_server_protocol::UserInput;
use codex_protocol::ThreadId;
use codex_protocol::models::MessagePhase;
use codex_protocol::openai_models::ReasoningEffort;
use pulldown_cmark::Event;
use pulldown_cmark::Parser;
use pulldown_cmark::TagEnd;
use serde::Deserialize;
use serde_json::Value;
use serde_json::json;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

pub(super) const THREAD_TITLE_MAX_CHARS: usize = 36;
const THREAD_TITLE_MODEL: &str = "gpt-6.1-terra";
const TITLE_INPUT_MAX_CHARS: usize = 2_000;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GeneratedThreadTitle {
    title: String,
}

impl App {
    pub(super) fn finish_thread_title_generation(
        &mut self,
        thread_id: ThreadId,
        destination: ThreadTitleDestination,
    ) {
        self.threads
            .pending_thread_titles
            .remove(&(thread_id, destination));
    }

    /// A saved manual name supersedes any pending title generation for that thread.
    pub(super) fn cancel_thread_title_generation(&mut self, thread_id: ThreadId) {
        self.threads
            .pending_thread_titles
            .retain(|(id, _), cancellation| {
                if *id == thread_id {
                    cancellation.cancel();
                    false
                } else {
                    true
                }
            });
    }

    /// Generate a title without blocking the UI loop.
    pub(super) fn generate_thread_title(
        &mut self,
        app_server: &mut AppServerSession,
        thread_id: ThreadId,
        destination: ThreadTitleDestination,
        source_text: &str,
        expected_name: Option<String>,
    ) {
        let request_handle = app_server.request_handle();
        if let AppServerRequestHandle::Cloud(_) = &request_handle
            && let ThreadTitleDestination::RenameSuggestion { request_id } = destination
        {
            self.chat_widget
                .apply_thread_name_suggestion(thread_id, request_id, /*suggestion*/ None);
            return;
        }
        if codex_protocol::openai_models::is_native_runtime_model(self.chat_widget.current_model())
        {
            if let ThreadTitleDestination::RenameSuggestion { request_id } = destination {
                self.chat_widget
                    .apply_thread_name_suggestion(thread_id, request_id, /*suggestion*/ None);
            }
            return;
        }
        let std::collections::hash_map::Entry::Vacant(entry) = self
            .threads
            .pending_thread_titles
            .entry((thread_id, destination))
        else {
            return;
        };
        let cancellation = entry.insert(CancellationToken::new()).clone();
        let (model, effort) = if (matches!(&request_handle, AppServerRequestHandle::Cloud(_))
            || self.chat_widget.config_ref().model_provider_id == "openai")
            && self.chat_widget.has_chatgpt_account()
            && self
                .chat_widget
                .model_catalog()
                .try_list_models()
                .is_ok_and(|models| models.iter().any(|model| model.model == THREAD_TITLE_MODEL))
        {
            (
                THREAD_TITLE_MODEL.to_string(),
                Some(ReasoningEffort::Medium),
            )
        } else {
            (self.chat_widget.current_model().to_string(), None)
        };
        let backend_id = app_server.backend_id();
        let event_sender = self.backend_completion_sender(backend_id);
        let (prompt, fallback_title) = match destination {
            ThreadTitleDestination::Automatic => {
                let fallback = fallback_thread_title(source_text);
                if !self.threads.side_threads.contains_key(&thread_id)
                    && let Some(title) = &fallback
                {
                    self.thread_views
                        .current_mut()
                        .chat_widget
                        .display_thread_name(thread_id, title.clone());
                }
                (thread_title_prompt(source_text), fallback)
            }
            ThreadTitleDestination::RenameSuggestion { .. } => (source_text.to_owned(), None),
        };
        if let AppServerRequestHandle::Cloud(handle) = request_handle {
            let writer = app_server.automatic_thread_name_writer(thread_id, expected_name);
            let mut shutdown = self.cloud_title_shutdown.subscribe();
            tokio::spawn(async move {
                let result = tokio::select! {
                    biased;
                    _ = cancellation.cancelled() => return,
                    _ = shutdown.changed() => Err(color_eyre::eyre::eyre!("shutting down")),
                    result = handle.generate_thread_title(&model, effort, prompt, thread_title_output_schema()) => result,
                };
                if let Some(title) = result
                    .as_deref()
                    .ok()
                    .and_then(parse_thread_title)
                    .or(fallback_title)
                {
                    writer.save(title, &cancellation).await;
                }
                event_sender.send(AppEvent::GeneratedThreadTitle {
                    backend_id,
                    cancellation,
                    thread_id,
                    temporary_thread_id: None,
                    destination,
                    result: result.map_err(|error| error.to_string()),
                });
            });
            return;
        }
        let config = self.chat_widget.config_ref();
        let options = TemporaryStructuredThreadOptions {
            kind: TemporaryThreadKind::Title,
            model,
            model_provider: config.model_provider_id.clone(),
            cwd: config.cwd.display().to_string(),
            active_permission_profile: config
                .permissions
                .active_permission_profile()
                .map(|profile| profile.id),
        };

        tokio::spawn(async move {
            let result = start_temporary_thread(&request_handle, options)
                .await
                .map(|thread| thread.thread.id)
                .map_err(|error| error.to_string());

            event_sender.send(AppEvent::ThreadTitleStarted {
                backend_id,
                origin: crate::app_event::OriginRequestHandle(request_handle),
                cancellation,
                thread_id,
                destination,
                prompt,
                expected_name,
                fallback_title,
                effort,
                result,
            });
        });
    }

    /// Register a started hidden thread and generate its structured title.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn on_thread_title_started(
        &mut self,
        app_server: &mut AppServerSession,
        request_handle: codex_app_server_client::AppServerRequestHandle,
        thread_id: ThreadId,
        destination: ThreadTitleDestination,
        prompt: String,
        expected_name: Option<String>,
        fallback_title: Option<String>,
        effort: Option<ReasoningEffort>,
        result: Result<String, String>,
        cancellation: CancellationToken,
    ) {
        if cancellation.is_cancelled() {
            if let Ok(temporary_thread_id) = result {
                tokio::spawn(async move {
                    unsubscribe_temporary_thread(&request_handle, temporary_thread_id).await;
                });
            }
            return;
        }
        let save_name = (destination == ThreadTitleDestination::Automatic)
            .then(|| app_server.automatic_thread_name_writer(thread_id, expected_name));
        let temporary_thread_id = match result
            .and_then(|id| ThreadId::from_string(&id).map_err(|error| error.to_string()))
        {
            Ok(id) => id,
            Err(error) => {
                tracing::debug!(%error, "failed to start title-generation thread");
                self.finish_thread_title_generation(thread_id, destination);
                if let (Some(writer), Some(title)) = (save_name, fallback_title) {
                    tokio::spawn(async move { writer.save(title, &cancellation).await });
                }
                if let ThreadTitleDestination::RenameSuggestion { request_id } = destination {
                    self.chat_widget.apply_thread_name_suggestion(
                        thread_id, request_id, /*suggestion*/ None,
                    );
                }
                return;
            }
        };

        if !self
            .backend_registry
            .observe(app_server.backend_id(), temporary_thread_id)
        {
            self.finish_thread_title_generation(thread_id, destination);
            tokio::spawn(async move {
                unsubscribe_temporary_thread(&request_handle, temporary_thread_id.to_string())
                    .await;
            });
            return;
        }
        let (sender, receiver) = mpsc::unbounded_channel();
        self.threads
            .temporary_structured_requests
            .insert(temporary_thread_id, (TemporaryThreadKind::Title, sender));

        let backend_id = app_server.backend_id();
        let event_sender = self.backend_completion_sender(backend_id);
        tokio::spawn(async move {
            let result = run_temporary_structured_turn(
                request_handle,
                TemporaryThreadKind::Title.turn_params(
                    temporary_thread_id.to_string(),
                    prompt,
                    thread_title_output_schema(),
                    effort,
                ),
                receiver,
                cancellation.clone(),
            )
            .await
            .map_err(|error| error.to_string());

            if let Some(save_name) = save_name
                && let Some(title) = result
                    .as_deref()
                    .ok()
                    .and_then(parse_thread_title)
                    .or(fallback_title)
            {
                save_name.save(title, &cancellation).await;
            }
            event_sender.send(AppEvent::GeneratedThreadTitle {
                backend_id,
                cancellation,
                thread_id,
                temporary_thread_id: Some(temporary_thread_id),
                destination,
                result,
            });
        });
    }

    /// Suggest a title from stored and live conversation items without persisting it.
    pub(super) async fn suggest_thread_name(
        &mut self,
        app_server: &mut AppServerSession,
        thread_id: ThreadId,
        request_id: uuid::Uuid,
    ) {
        if self.chat_widget.thread_id() != Some(thread_id) {
            return;
        }

        let Some(channel) = self.threads.thread_event_channels.get(&thread_id) else {
            self.chat_widget
                .apply_thread_name_suggestion(thread_id, request_id, /*suggestion*/ None);
            return;
        };

        let prompt = {
            let store = channel.store.lock().await;
            let saved = store
                .turns
                .iter()
                .flat_map(|turn| turn.item_payloads().map(|item| (turn.id.as_str(), item)));
            let live = store.buffer.iter().filter_map(|event| {
                let ThreadBufferedEvent::Notification(notification) = event else {
                    return None;
                };
                let ServerNotification::ItemCompleted(item) = notification.as_ref() else {
                    return None;
                };
                Some((item.turn_id.as_str(), &item.item.payload))
            });
            rename_suggestion_prompt(saved.chain(live), self.chat_widget.thread_name().as_deref())
        };

        let Some(prompt) = prompt else {
            self.chat_widget
                .apply_thread_name_suggestion(thread_id, request_id, /*suggestion*/ None);
            return;
        };

        self.generate_thread_title(
            app_server,
            thread_id,
            ThreadTitleDestination::RenameSuggestion { request_id },
            &prompt,
            /*expected_name*/ None,
        );
    }
}

/// Constrain generated metadata to one nonempty title within the display limit.
pub(super) fn thread_title_output_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "title": {
                "type": "string",
                "minLength": 1,
                "maxLength": THREAD_TITLE_MAX_CHARS,
            },
        },
        "required": ["title"],
        "additionalProperties": false,
    })
}

/// Desktop shows a single line from the first message until a generated title is available.
fn fallback_thread_title(message: &str) -> Option<String> {
    const MAX_CHARS: usize = 60;
    let excerpt = title_excerpt(message);
    let mut text = String::new();
    for event in Parser::new(&excerpt) {
        match event {
            Event::Text(value) | Event::Code(value) => text.push_str(&value),
            Event::SoftBreak
            | Event::HardBreak
            | Event::Rule
            | Event::End(
                TagEnd::Paragraph | TagEnd::Heading(_) | TagEnd::Item | TagEnd::CodeBlock,
            ) => text.push(' '),
            _ => {}
        }
    }
    let mut title = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = title.char_indices().skip(MAX_CHARS - 1);
    if let Some((end, _)) = chars.next()
        && chars.next().is_some()
    {
        title.truncate(title[..end].trim_end().len());
        title.push('…');
    }
    (!title.is_empty()).then_some(title)
}

fn title_excerpt(text: &str) -> String {
    text.trim().chars().take(TITLE_INPUT_MAX_CHARS).collect()
}

fn thread_title_instructions() -> String {
    format!(
        "Generate a concise, single-line task title of at most \
  {THREAD_TITLE_MAX_CHARS} characters and under five words where possible. \
  Lead with the most distinctive subject or problem so the first three words identify \
  the task on their own. Avoid generic opening verbs such as Fix, Update, or Investigate. \
  Capitalize only the first word unless the \
  user's language, proper nouns, acronyms, or code terms require otherwise. \
  Preserve ticket references exactly. Write in the user's language. \
  Do not use quotes, markdown, or trailing punctuation. \
  Do not answer the request."
    )
}

pub(super) fn thread_title_prompt(user_message: &str) -> String {
    let instructions = thread_title_instructions();
    let context = json!({ "user": title_excerpt(user_message) });
    format!("{instructions}\n\nUser prompt:\n{context}")
}

pub(super) fn user_message_text(content: &[UserInput]) -> Option<String> {
    let text = content
        .iter()
        .filter_map(|item| match item {
            UserInput::Text { text, .. } => {
                Some(crate::user_prompt::extract_prompt_request_with_offset(text).0)
            }
            _ => None,
        })
        .collect::<Vec<_>>()
        .join(" ");
    (!text.trim().is_empty()).then_some(text)
}

/// Like Desktop, name the current work from two exchanges and the existing title.
fn rename_suggestion_prompt<'a>(
    items: impl DoubleEndedIterator<Item = (&'a str, &'a ThreadItemPayload)>,
    previous_title: Option<&str>,
) -> Option<String> {
    #[derive(Default)]
    struct Exchange<'a> {
        id: Option<&'a str>,
        user: Option<String>,
        answer: Option<&'a str>,
        legacy_answer: Option<&'a str>,
    }

    let mut turns: [Exchange; 2] = Default::default();
    // A turn can span saved and live items. One slot per role keeps the latest copy.
    for (id, item) in items.rev() {
        // Stop on older dialogue, not on a late tool completion from another turn.
        let slot = turns
            .iter_mut()
            .find(|turn| turn.id.is_none_or(|key| key == id));
        match item {
            ThreadItemPayload::UserMessage { content, .. } => {
                let Some(turn) = slot else { break };
                if turn.user.is_none()
                    && let Some(text) = user_message_text(content)
                {
                    turn.id = Some(id);
                    turn.user = Some(title_excerpt(&text));
                }
            }
            ThreadItemPayload::AgentMessage { text, phase, .. }
                if matches!(phase, Some(MessagePhase::FinalAnswer) | None)
                    && !crate::chatwidget::is_private_realtime_agent_item(item)
                    && !text.trim().is_empty() =>
            {
                let Some(turn) = slot else { break };
                // A late request can reopen a turn after an earlier final answer.
                if turn.user.is_some() {
                    continue;
                }
                turn.id = Some(id);
                if phase.is_some() {
                    turn.answer.get_or_insert(text);
                } else {
                    turn.legacy_answer.get_or_insert(text);
                }
            }
            _ => continue,
        }
        if turns.iter().all(|turn| turn.user.is_some()) {
            break;
        }
    }
    let turns = turns
        .iter()
        .rev()
        .filter(|turn| turn.id.is_some())
        .map(|turn| {
            json!({
                "assistant": turn.answer.or(turn.legacy_answer).map(title_excerpt),
                "user": turn.user,
            })
        })
        .collect::<Vec<_>>();
    if turns.is_empty() {
        return None;
    }
    let instructions = thread_title_instructions();
    let context = json!({
        "previousTitle": previous_title.map(title_excerpt),
        "turns": turns,
    });
    Some(format!(
        "{instructions}\n\
         Prioritize the current task and latest substantive user request. \
         Use the previous title as a hint only if it still describes the subject.\n\n\
         Recent conversation messages:\n{context}"
    ))
}

/// Normalize a generated title and truncate it without splitting Unicode characters.
pub(super) fn parse_thread_title(response: &str) -> Option<String> {
    if !response.trim_start().starts_with('{') {
        return None;
    }

    let title = serde_json::from_str::<GeneratedThreadTitle>(response)
        .ok()?
        .title;

    let normalized = title
        .trim()
        .trim_matches(|character| matches!(character, '"' | '\'' | '`' | '“' | '”' | '‘' | '’'))
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_end_matches(['.', '?', '!'])
        .trim_end()
        .to_string();

    if normalized.is_empty() {
        return None;
    }

    Some(normalized.chars().take(THREAD_TITLE_MAX_CHARS).collect())
}

#[cfg(test)]
#[path = "thread_title_tests.rs"]
mod tests;
