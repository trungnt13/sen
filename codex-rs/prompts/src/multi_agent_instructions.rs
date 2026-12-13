//! Assembles multi-agent role instructions from selected text and runtime capabilities.
//! The segment owns rendering and attribution; consumers select and capture its inputs.

use crate::without_update_plan_instructions;
use codex_context_fragments::ContextualUserFragment;
use codex_protocol::models::ContentItem;
use codex_protocol::models::ContentItemKind;
use codex_protocol::models::input_text;

const DEFAULT_MULTI_AGENT_V2_MODEL_OVERRIDE_USAGE_HINT_TEXT: &str = "Only set `model` or `reasoning_effort` when explicitly requested by the user, applicable `AGENTS.md` instructions, or skill instructions.";
const DEFAULT_MULTI_AGENT_V2_WAIT_AGENT_USAGE_HINT_TEXT: &str =
    "When calling `wait_agent`, prefer longer waits (minutes) to avoid busy polling.";
const DEFAULT_MULTI_AGENT_V2_SHARED_USAGE_HINT_TEXT: &str = r#"Before using `spawn_agent` to start workers, use `list_agents` to check their status and `followup_task` to reuse an existing child with relevant scope and warmed context for the new task. Use `interrupt_agent` to interrupt a running turn.

If the board is available, use `post` for updates that should not start work; add `agents_to_notify` to notify specific agents.

In Code Mode, call these tools through `exec` using their exact names under `tools`. If the runtime exposes a tool as direct-only, use its listed direct entry point. Do not assume a fixed namespace.

All agents share the same directory. In detail:
- All agents have access to the same container and filesystem as you.
- All agents use the same current working directory.
- As a result, edits made by one agent are immediately visible to all other agents.
"#;

/// Multi-agent role text and the captured capabilities used to render its context segment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MultiAgentRoleInstructions {
    /// Complete role body.
    Configured(String),
    /// Role for a child whose tools cannot delegate further.
    RestrictedChild,
    /// Selected catalog or bundled text, composed with captured runtime guidance.
    Composed {
        version: codex_protocol::protocol::MultiAgentVersion,
        base: String,
        omit_update_plan_instructions: bool,
        wait_agent_enabled: bool,
        expose_model_overrides: bool,
    },
}

impl MultiAgentRoleInstructions {
    /// Keep configured and model-owned role text, but do not teach a leaf to delegate.
    pub fn at_depth_limit(self) -> Self {
        let Self::Composed {
            base,
            version,
            omit_update_plan_instructions,
            ..
        } = self
        else {
            return self;
        };
        let bundled = crate::ResolvedMultiAgentMessages::for_roles(version, /*model*/ None);
        let role = if base == bundled.root.text() {
            "You are the root agent.".to_owned()
        } else if base == bundled.subagent.text()
            && version == codex_protocol::protocol::MultiAgentVersion::V2
        {
            "You are an agent in a team of agents collaborating to complete a task.\nYour final response goes to your parent agent.".to_owned()
        } else {
            // Some catalog roles include the old delegation instructions in the base itself.
            let role = base
                .lines()
                .filter(|line| {
                    !line.starts_with("You can spawn sub-agents to handle subtasks,")
                        && !line.starts_with("You can use `spawn_agent` to create a new agent,")
                        && *line != "Child agents can also spawn their own sub-agents."
                })
                .collect::<Vec<_>>()
                .join("\n");
            if omit_update_plan_instructions {
                without_update_plan_instructions(&role)
            } else {
                role
            }
        };
        Self::Configured(format!(
            "{role}\nYou cannot spawn agents. Agents share the working directory and can see each other's edits."
        ))
    }

    /// Content classification shared by role producers and inherited-history filtering.
    pub const KIND: &str = "multi_agent.role_instructions";
    /// Kept separate so restricted children can drop inherited collaboration roles.
    pub const RESTRICTED_CHILD_KIND: &str = "multi_agent.restricted_child";
}

impl ContextualUserFragment for MultiAgentRoleInstructions {
    fn content_kind(&self) -> ContentItemKind {
        ContentItemKind(
            match self {
                Self::RestrictedChild => Self::RESTRICTED_CHILD_KIND,
                Self::Configured(_) | Self::Composed { .. } => Self::KIND,
            }
            .to_string(),
        )
    }

    fn role(&self) -> &'static str {
        "developer"
    }

    fn markers(&self) -> (&'static str, &'static str) {
        match self {
            Self::Configured(text) if Self::matches_text(text) => ("", ""),
            Self::Configured(_) | Self::Composed { .. } | Self::RestrictedChild => {
                Self::type_markers()
            }
        }
    }

    fn type_markers() -> (&'static str, &'static str) {
        ("<multi_agent_role>", "</multi_agent_role>")
    }

    fn body(&self) -> ContentItem {
        input_text(match self {
            Self::Configured(text) => text.clone(),
            Self::RestrictedChild => "Collaboration tools are unavailable to this subagent. Finish the task yourself. Your final response goes to your parent agent.".to_string(),
            Self::Composed {
                version,
                base,
                omit_update_plan_instructions,
                wait_agent_enabled,
                expose_model_overrides,
            } => {
                let base = if *omit_update_plan_instructions {
                    without_update_plan_instructions(base)
                } else {
                    base.clone()
                };
                let wait_agent_guidance = if *wait_agent_enabled {
                    format!("{DEFAULT_MULTI_AGENT_V2_WAIT_AGENT_USAGE_HINT_TEXT}\n\n")
                } else {
                    String::new()
                };
                let shared = if *version == codex_protocol::protocol::MultiAgentVersion::V3 {
                    "Agents share the working directory and can see each other's edits.\n\nUse `followup_task` to assign more work to an existing child. If the board is available, use `post` for passive updates.\n"
                } else {
                    DEFAULT_MULTI_AGENT_V2_SHARED_USAGE_HINT_TEXT
                };
                let mut text = format!("{base}\n{shared}\n{wait_agent_guidance}")
                    .trim_end()
                    .to_owned();
                if *expose_model_overrides {
                    text.push_str("\n\n");
                    text.push_str(DEFAULT_MULTI_AGENT_V2_MODEL_OVERRIDE_USAGE_HINT_TEXT);
                }
                text
            }
        })
    }
}

#[cfg(test)]
#[path = "multi_agent_instructions_tests.rs"]
mod tests;
