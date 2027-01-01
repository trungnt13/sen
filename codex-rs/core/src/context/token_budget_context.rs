use super::ContextualUserFragment;
use super::world_state::PreviousSectionState;
use super::world_state::WorldStateSection;
use crate::config::HistoryNotesConfig;
use crate::config::RecentNotes;
use crate::context::world_state::Placement;
use crate::context::world_state::SectionTransition;
use crate::context::world_state::WorldStateUpdate;
use crate::context::world_state::WorldStateUpdateContent;
use crate::session::step_context::StepContext;
use crate::state::AutoCompactWindowIds;
use codex_context_fragments::AnnotatedContent;
use codex_context_fragments::message_from_parts;
use codex_context_fragments::set_annotated_content;
use codex_context_fragments::to_annotated_content;
use codex_history::ResponseItemEnvelope;
use codex_protocol::AgentPath;
use codex_protocol::models::ContentItem;
use codex_protocol::models::ContentItemKind;
use codex_protocol::models::ContentItemMetadata;
use codex_protocol::models::FunctionCallOutputPayload;
use codex_protocol::models::ResponseItem;
use codex_protocol::models::input_text;
use codex_protocol::protocol::CONTEXT_WINDOW_CLOSE_TAG;
use codex_protocol::protocol::CONTEXT_WINDOW_GUIDANCE_CLOSE_TAG;
use codex_protocol::protocol::CONTEXT_WINDOW_GUIDANCE_OPEN_TAG;
use codex_protocol::protocol::CONTEXT_WINDOW_OPEN_TAG;

const AGENT_LINE: &str = "Agent name: ";
const WINDOW_KIND: &str = "token_budget.context_window";
const PREVIOUS_WINDOW_LINE: &str = "Previous context window id: ";
const CURRENT_WINDOW_LINE: &str = "Current context window id: ";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TokenBudgetContext {
    agent_path: AgentPath,
    ids: AutoCompactWindowIds,
    as_tool_output: bool,
}

impl TokenBudgetContext {
    /// Returns no hint when the step cannot use window IDs.
    pub(crate) fn for_step(step: &StepContext, ids: AutoCompactWindowIds) -> Option<Self> {
        step.includes_window_metadata().then(|| Self {
            agent_path: step
                .turn
                .session_source
                .get_agent_path()
                .unwrap_or_else(AgentPath::root),
            ids,
            as_tool_output: step
                .token_budget
                .as_ref()
                .is_some_and(|budget| budget.context_window_as_tool_output)
                // Saved note text must not gain developer authority.
                || step
                    .extension_data
                    .get::<HistoryNotesConfig>()
                    .is_some_and(|selection| selection.recent_notes == RecentNotes::Content),
        })
    }

    /// Only audio checkpoints reuse the old prompt in a new window. Keep note
    /// attribution intact and never promote saved tool text to developer input.
    pub(crate) fn refresh_after_audio(
        items: &mut Vec<ResponseItemEnvelope>,
        step: &StepContext,
        ids: AutoCompactWindowIds,
    ) {
        let mut window = Self::for_step(step, ids);
        let mut hints = Vec::new();
        items.retain_mut(|item| match &**item {
            ResponseItem::Message { role, .. }
                if role == "developer"
                    && item
                        .internal_chat_message_metadata_passthrough()
                        .and_then(|meta| meta.content_item_kinds.as_ref())
                        .is_some_and(|kinds| kinds.iter().any(|kind| kind.0 == WINDOW_KIND)) =>
            {
                let mut parts = to_annotated_content(item).expect("message");
                parts.retain(|part| part.kind().0 != WINDOW_KIND);
                if parts.is_empty() {
                    return false;
                }
                set_annotated_content(item, parts);
                true
            }
            ResponseItem::FunctionCallOutput {
                call_id: None,
                namespace: Some(namespace),
                name: Some(name),
                output,
                ..
            } if namespace == "agent" && name == "thread_hint" => {
                let Some(text) = output
                    .text_content()
                    .filter(|text| Self::matches_legacy_fragment("tool", text))
                else {
                    return true;
                };
                // The tool form flattens the header and note fragments into one string.
                let Some(tail) = text.splitn(4, '\n').nth(3) else {
                    return false;
                };
                let notes = if tail.starts_with(PREVIOUS_WINDOW_LINE) {
                    tail.split_once('\n').map_or("", |(_, notes)| notes)
                } else {
                    tail
                };
                if notes.is_empty() {
                    return false;
                }
                if let Some(window) = &mut window {
                    window.as_tool_output = true;
                    hints.push(AnnotatedContent::text(
                        notes,
                        ContentItemKind("notes.thread_hint".into()),
                        ContentItemMetadata::tool(None),
                    ));
                    return false;
                }
                let saved = FunctionCallOutputPayload::from_text(notes.to_owned());
                if let ResponseItem::FunctionCallOutput { output, .. } = &mut **item {
                    *output = saved;
                }
                true
            }
            _ => true,
        });
        if let Some(window) = window {
            let mut hint = window.render_with_hints(hints);
            hint.set_turn_id_if_missing(&step.turn.sub_id);
            items.push(ResponseItemEnvelope::new(hint));
        }
    }

    fn description(&self) -> String {
        let first_window_id = &self.ids.first_window_id;
        let window_id = &self.ids.window_id;
        let mut lines = vec![
            format!("{AGENT_LINE}{}", self.agent_path),
            format!("First context window id: {first_window_id}"),
            format!("{CURRENT_WINDOW_LINE}{window_id}"),
        ];
        if let Some(previous_window_id) = &self.ids.previous_window_id {
            lines.push(format!("{PREVIOUS_WINDOW_LINE}{previous_window_id}"));
        }
        lines.join("\n")
    }

    /// Renders the window fields together with any hints supplied for this window.
    pub(crate) fn render_with_hints(&self, hints: Vec<AnnotatedContent>) -> ResponseItem {
        if self.as_tool_output {
            let mut text = self.description();
            for hint in hints {
                if let Some(hint) = hint.into_parts().0.into_text() {
                    text.push('\n');
                    text.push_str(&hint);
                }
            }
            return ResponseItem::FunctionCallOutput {
                id: None,
                call_id: None,
                namespace: Some("agent".into()),
                name: Some("thread_hint".into()),
                output: FunctionCallOutputPayload::from_text(text),
                internal_chat_message_metadata_passthrough: None,
            };
        }
        let (open, close) = self.markers();
        let annotate = |content| {
            AnnotatedContent::from_parts(content, self.content_kind(), self.content_metadata())
        };
        let mut content = vec![annotate(input_text(open)), annotate(self.body())];
        for hint in hints {
            content.push(hint);
            content.push(annotate(input_text("\n")));
        }
        content.push(annotate(input_text(close)));
        message_from_parts(self.role(), content)
    }
}

impl ContextualUserFragment for TokenBudgetContext {
    fn content_kind(&self) -> ContentItemKind {
        ContentItemKind(WINDOW_KIND.to_string())
    }

    fn role(&self) -> &'static str {
        "developer"
    }

    fn markers(&self) -> (&'static str, &'static str) {
        Self::type_markers()
    }

    fn type_markers() -> (&'static str, &'static str) {
        (CONTEXT_WINDOW_OPEN_TAG, CONTEXT_WINDOW_CLOSE_TAG)
    }

    fn body(&self) -> ContentItem {
        input_text(format!("\n{}\n", self.description()))
    }
}

impl WorldStateSection for TokenBudgetContext {
    const ID: &'static str = "context_window";
    type Snapshot = AgentPath;

    // The snapshot omits the window, so compare the last ID the model was shown. Forks
    // inherit the source's hint. Append a new one to keep their cached prefix.
    const NEEDS_LATEST_FRAGMENT: bool = true;

    fn matches_legacy_fragment(role: &str, text: &str) -> bool {
        matches!(role, "developer" | "tool")
            && text
                .strip_prefix(CONTEXT_WINDOW_OPEN_TAG)
                .unwrap_or(text)
                .trim_start()
                .starts_with(AGENT_LINE)
            && text.contains(CURRENT_WINDOW_LINE)
    }

    fn has_retained_fragment_matcher() -> bool {
        true
    }

    fn matches_retained_fragment(role: &str, text: &str) -> bool {
        Self::matches_legacy_fragment(role, text)
    }

    fn render_diff(
        &self,
        previous: PreviousSectionState<'_, Self::Snapshot>,
    ) -> SectionTransition<Self::Snapshot> {
        self.render_retained_diff(previous, /*retained*/ None)
    }

    fn render_retained_diff(
        &self,
        previous: PreviousSectionState<'_, Self::Snapshot>,
        retained: Option<&str>,
    ) -> SectionTransition<Self::Snapshot> {
        let mut updates = Vec::new();
        let shown = retained.and_then(|text| {
            text.lines()
                .find_map(|line| line.strip_prefix(CURRENT_WINDOW_LINE))
        });
        let needs_window = shown != Some(self.ids.window_id.to_string().as_str())
            || matches!(previous, PreviousSectionState::Known(path) if path != &self.agent_path);
        if needs_window {
            updates.push(if self.as_tool_output {
                WorldStateUpdate {
                    placement: Placement::Standalone,
                    content: WorldStateUpdateContent::Item(Box::new(
                        self.render_with_hints(Vec::new()),
                    )),
                }
            } else {
                WorldStateUpdate::fragment(self.clone()).standalone()
            });
        }
        (Some(self.agent_path.clone()), updates)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ContextWindowGuidance {
    message: String,
}

impl ContextWindowGuidance {
    pub(crate) fn new(message: &str) -> Self {
        Self {
            message: message.to_string(),
        }
    }
}

impl ContextualUserFragment for ContextWindowGuidance {
    fn content_kind(&self) -> ContentItemKind {
        ContentItemKind("token_budget.context_window_guidance".to_string())
    }

    fn role(&self) -> &'static str {
        "developer"
    }

    fn markers(&self) -> (&'static str, &'static str) {
        Self::type_markers()
    }

    fn type_markers() -> (&'static str, &'static str) {
        (
            CONTEXT_WINDOW_GUIDANCE_OPEN_TAG,
            CONTEXT_WINDOW_GUIDANCE_CLOSE_TAG,
        )
    }

    fn body(&self) -> ContentItem {
        input_text(format!("\n{}\n", self.message))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TokenBudgetRemainingContext {
    tokens_left: Option<i64>,
}

impl TokenBudgetRemainingContext {
    pub(crate) fn new(tokens_left: i64) -> Self {
        Self {
            tokens_left: Some(tokens_left),
        }
    }

    pub(crate) fn unknown() -> Self {
        Self { tokens_left: None }
    }
}

impl ContextualUserFragment for TokenBudgetRemainingContext {
    fn content_kind(&self) -> ContentItemKind {
        ContentItemKind("token_budget.remaining_tokens".to_string())
    }

    fn role(&self) -> &'static str {
        "developer"
    }

    fn markers(&self) -> (&'static str, &'static str) {
        Self::type_markers()
    }

    fn type_markers() -> (&'static str, &'static str) {
        ("", "")
    }

    fn body(&self) -> ContentItem {
        input_text(match self.tokens_left {
            Some(tokens_left) => {
                format!("You have {tokens_left} tokens left in this context window.")
            }
            None => "You have unknown tokens left in this context window.".to_string(),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TokenBudgetReminder {
    message: String,
}

impl TokenBudgetReminder {
    pub(crate) const KIND: &str = "token_budget.reminder";

    pub(crate) fn message(&self) -> &str {
        &self.message
    }

    pub(crate) fn new(message_template: &str, n_remaining: i64) -> Self {
        Self::from_message(message_template.replace("{n_remaining}", &n_remaining.to_string()))
    }

    pub(crate) fn from_message(message: String) -> Self {
        Self { message }
    }
}

impl ContextualUserFragment for TokenBudgetReminder {
    fn content_kind(&self) -> ContentItemKind {
        ContentItemKind(Self::KIND.to_string())
    }

    fn role(&self) -> &'static str {
        "developer"
    }

    fn markers(&self) -> (&'static str, &'static str) {
        Self::type_markers()
    }

    fn type_markers() -> (&'static str, &'static str) {
        ("", "")
    }

    fn body(&self) -> ContentItem {
        input_text(self.message.clone())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AutoCompactFallbackPrompt {
    message: String,
}

impl AutoCompactFallbackPrompt {
    pub(crate) fn new(message: &str) -> Self {
        Self {
            message: message.to_string(),
        }
    }
}

impl ContextualUserFragment for AutoCompactFallbackPrompt {
    fn content_kind(&self) -> ContentItemKind {
        ContentItemKind("compaction.auto_fallback_prompt".to_string())
    }

    fn role(&self) -> &'static str {
        "developer"
    }

    fn markers(&self) -> (&'static str, &'static str) {
        Self::type_markers()
    }

    fn type_markers() -> (&'static str, &'static str) {
        ("", "")
    }

    fn body(&self) -> ContentItem {
        input_text(self.message.clone())
    }
}
