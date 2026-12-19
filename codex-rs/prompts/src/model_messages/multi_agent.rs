//! Resolves multi-agent role bases while preserving catalog provenance.

use super::ResolvedMessage;
use codex_protocol::openai_models::ModelInfo;
use codex_protocol::openai_models::MultiAgentMessages;
use codex_protocol::protocol::MultiAgentVersion;

const DEFAULT_MULTI_AGENT_V2_ROOT_AGENT_USAGE_HINT_TEXT: &str = r#"You are `/root`, the primary agent in a team of agents collaborating to fulfill the user's goals.

Child agents can also spawn their own sub-agents.

You can decide how much context you want to propagate to your sub-agents with the `fork_turns` parameter.
"#;
const DEFAULT_MULTI_AGENT_V2_SUBAGENT_USAGE_HINT_TEXT: &str = r#"You are an agent in a team of agents collaborating to complete a task.

You can spawn sub-agents to handle subtasks, and those sub-agents can spawn their own sub-agents.

When you provide a response in the final channel, that content is immediately delivered back to your parent agent.
"#;

/// Model-only role bases for runtime selection.
#[derive(Debug, Clone, Copy)]
pub struct ResolvedMultiAgentMessages<'a> {
    pub role_version: MultiAgentVersion,
    pub tools_in_code_mode: Option<bool>,
    pub root: ResolvedMessage<'a>,
    pub subagent: ResolvedMessage<'a>,
}

impl<'a> ResolvedMultiAgentMessages<'a> {
    /// A model inheriting V3 needs roles that describe the tree's tools.
    pub fn for_roles(version: MultiAgentVersion, model: Option<&'a ModelInfo>) -> Self {
        let messages = model
            .filter(|model| {
                version != MultiAgentVersion::V3 || model.multi_agent_version == Some(version)
            })
            .and_then(|model| model.model_messages.as_ref())
            .and_then(|messages| messages.multi_agent.as_ref());
        Self {
            tools_in_code_mode: model.and_then(|model| model.multi_agent_tools_in_code_mode),
            ..Self::new(messages, version)
        }
    }

    pub(crate) fn new(
        messages: Option<&'a MultiAgentMessages>,
        role_version: MultiAgentVersion,
    ) -> Self {
        let role = messages.and_then(|messages| messages.role.as_ref());
        let (root, subagent) = if role_version == MultiAgentVersion::V3 {
            (
                "You are `/root`. Use `spawn_agent` to delegate work and `followup_task` to give an existing worker a new task, including after it stops. If available, use `send_message` for direct messages. If using a shared channel, tell workers where to post progress. Use `stop_agent` to stop a worker when its work is no longer needed.",
                "You are a worker. Use the agreed shared channel or available direct tools to communicate. Your final result is delivered automatically. If your runtime supports self-stop, you can call `stop_agent` with your own path to stop early; otherwise return your result.",
            )
        } else {
            (
                DEFAULT_MULTI_AGENT_V2_ROOT_AGENT_USAGE_HINT_TEXT,
                DEFAULT_MULTI_AGENT_V2_SUBAGENT_USAGE_HINT_TEXT,
            )
        };
        Self {
            role_version,
            tools_in_code_mode: None,
            root: ResolvedMessage::new(role.and_then(|role| role.root.as_deref()), root),
            subagent: ResolvedMessage::new(
                role.and_then(|role| role.subagent.as_deref()),
                subagent,
            ),
        }
    }
}
