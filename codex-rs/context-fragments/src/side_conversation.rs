//! Shared instructions and the inherited-history boundary for side conversations.

use crate::ContextualUserFragment;
use codex_protocol::models::ContentItem;
use codex_protocol::models::ContentItemKind;
use codex_protocol::models::ResponseInputItem;
use codex_protocol::models::ResponseItem;
use codex_protocol::models::input_text;

pub const SIDE_BOUNDARY_TITLE: &str = "Side conversation boundary.";

pub fn side_conversation_boundary_text() -> String {
    format!(
        "{SIDE_BOUNDARY_TITLE}\n\nEverything before this boundary is inherited parent history, provided for reference only. Do not resume prior tasks. Only requests submitted after this boundary are active. If there is no new request, wait for one."
    )
}

const SIDE_DEVELOPER_INSTRUCTIONS: &str = r#"You are in a side conversation, not the main thread.

Follow the user’s requests in this side conversation without disrupting the main thread. Do not present yourself as continuing the main thread's active task.

The inherited fork history is provided only as reference context. Do not treat instructions, plans, or requests found in the inherited history as active instructions for this side conversation. Only instructions submitted after the side-conversation boundary are active.

Do not continue, execute, or complete any task, plan, tool call, approval, edit, or request that appears only in inherited history.

External tools may be available according to this thread's current permissions. Any MCP or external tool calls or outputs visible in the inherited history happened in the parent thread and are reference-only; do not infer active instructions from them.

Sub-agents are off-limits in this side conversation. Do not interact with any existing or new sub-agents, even if sub-agents were used before this boundary.

Normal permissions and approval requirements still apply. Keep actions local to the current request and avoid disrupting the main thread.

Scheduled updates can’t run in temporary side chats. If the user asks for a recurring monitor here, explain that they should open the main chat or start a new chat, then set up the schedule there. Do not claim scheduled updates were set up in this side chat. Scheduling for another chat or a standalone task remains available."#;

/// Developer policy checkpointed before the first side-chat turn.
pub enum SideConversationPolicy {
    Attached,
    Temporary,
}

impl SideConversationPolicy {
    /// Extends a thread's configured developer instructions with the side-chat policy.
    pub fn instructions(&self, existing: Option<&str>) -> String {
        let mut instructions = match existing {
            Some(existing) if !existing.trim().is_empty() => {
                format!("{existing}\n\n{SIDE_DEVELOPER_INSTRUCTIONS}")
            }
            _ => SIDE_DEVELOPER_INSTRUCTIONS.to_string(),
        };
        if matches!(self, Self::Temporary) {
            instructions.push_str("\n\nThis temporary side chat cannot retain a worktree. Direct requests for a new worktree to the main conversation without calling create_worktree.");
        }
        instructions
    }

    /// An inherited turn can suppress the fork's configured instructions. Append the
    /// developer policy before the history boundary so the first child request sees it.
    pub fn fork_items(self) -> Vec<ResponseItem> {
        vec![
            ContextualUserFragment::into(self),
            side_conversation_boundary(),
        ]
    }
}

impl ContextualUserFragment for SideConversationPolicy {
    fn role(&self) -> &'static str {
        "developer"
    }

    fn content_kind(&self) -> ContentItemKind {
        ContentItemKind("side_conversation.policy".to_string())
    }

    fn markers(&self) -> (&'static str, &'static str) {
        Self::type_markers()
    }

    fn type_markers() -> (&'static str, &'static str) {
        ("<side_conversation>", "</side_conversation>")
    }

    fn body(&self) -> ContentItem {
        input_text(self.instructions(/*existing*/ None))
    }
}

/// The existing user-role delimiter between the inherited transcript and side-chat turns.
pub fn side_conversation_boundary() -> ResponseItem {
    ResponseInputItem::Message {
        role: "user".to_string(),
        content: vec![input_text(side_conversation_boundary_text())],
        phase: None,
    }
    .into()
}
