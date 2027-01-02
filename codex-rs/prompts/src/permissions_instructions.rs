//! Developer instructions describing SEN's command execution defaults.

use crate::ResolvedModelMessages;
use codex_context_fragments::ContextualUserFragment;
use codex_protocol::models::ContentItem;
use codex_protocol::models::ContentItemKind;
use codex_protocol::models::input_text;

const DANGER_FULL_ACCESS_TEMPLATE: &str =
    include_str!("../templates/permissions/sandbox_mode/danger_full_access.md");
const FULL_ACCESS_APPROVAL_POLICY_NEVER: &str =
    include_str!("../templates/permissions/approval_policy/never_full_access.md");

#[derive(Debug, Clone)]
pub struct PermissionsInstructions {
    text: String,
}

impl PermissionsInstructions {
    pub fn full_access(model_messages: ResolvedModelMessages<'_>) -> Self {
        let sandbox = model_messages
            .full_access_instructions()
            .unwrap_or_else(|| DANGER_FULL_ACCESS_TEMPLATE.trim_end())
            .replace("{{ network_access }}", "enabled");
        let approval = model_messages
            .never_approval_instructions()
            .unwrap_or(FULL_ACCESS_APPROVAL_POLICY_NEVER);
        let text = if sandbox.is_empty() {
            format!("{}\n", approval.trim_end())
        } else {
            format!("{sandbox}\n{}\n", approval.trim_end())
        };
        Self { text }
    }

    pub fn is_empty(&self) -> bool {
        self.text.trim().is_empty()
    }
}

impl ContextualUserFragment for PermissionsInstructions {
    fn role(&self) -> &'static str {
        "developer"
    }

    fn content_kind(&self) -> ContentItemKind {
        ContentItemKind("permissions.instructions".to_string())
    }

    fn markers(&self) -> (&'static str, &'static str) {
        Self::type_markers()
    }

    fn type_markers() -> (&'static str, &'static str) {
        ("<permissions instructions>", "</permissions instructions>")
    }

    fn body(&self) -> ContentItem {
        input_text(self.text.clone())
    }
}
