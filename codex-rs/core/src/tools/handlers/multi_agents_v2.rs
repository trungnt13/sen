//! Implements the MultiAgentV2 collaboration tool surface.

use crate::agent::AgentStatus;
use crate::agent::agent_resolver::resolve_agent_target;
use crate::agent::types::AgentMessage;
use crate::function_tool::FunctionCallError;
use crate::tools::context::ToolCallSource;
use crate::tools::context::ToolInvocation;
use crate::tools::context::ToolOutput;
use crate::tools::context::ToolPayload;
use crate::tools::context::boxed_tool_output;
use crate::tools::handlers::multi_agents_common::*;
use crate::tools::handlers::parse_arguments;
use crate::tools::registry::CoreToolRuntime;
use crate::tools::registry::ToolExecutor;
use codex_features::Feature;
use codex_protocol::AgentPath;
use codex_protocol::SessionId;
use codex_protocol::items::CollabAgentTool;
use codex_protocol::items::CollabAgentToolCallItem;
use codex_protocol::items::CollabAgentToolCallStatus;
use codex_protocol::items::SubAgentActivityItem;
use codex_protocol::items::TurnItem;
use codex_protocol::openai_models::ReasoningEffort;
use codex_protocol::protocol::SubAgentActivityKind;
use codex_tools::ToolName;
use serde::Deserialize;
use serde::Serialize;

pub(crate) use followup_task::Handler as FollowupTaskHandler;
pub(crate) use interrupt_agent::Handler::Interrupt as InterruptAgentHandler;
pub(crate) use interrupt_agent::Handler::Stop as StopAgentHandler;
pub(crate) use list_agents::Handler as ListAgentsHandler;
pub(crate) use send_message::Handler as SendMessageHandler;
pub(crate) use spawn::Handler as SpawnAgentHandler;
pub(crate) use wait::Handler as WaitAgentHandler;

mod followup_task;
mod interrupt_agent;
mod list_agents;
mod message_tool;
mod send_message;
mod spawn;
pub(crate) mod wait;

fn record_guardian_handoff(
    session: &crate::session::session::Session,
    turn: &crate::session::turn_context::TurnContext,
    source: &ToolCallSource,
    recipient: &AgentPath,
) {
    if let ToolCallSource::CodeMode { cell_id, .. } = source
        && turn
            .config
            .features
            .enabled(Feature::GuardianRootHandoffContext)
        && session.session_id() == SessionId::from(session.thread_id)
        && !recipient.is_root()
        && let Some(waits) = session
            .services
            .code_mode_service
            .cell_waits(cell_id.clone())
    {
        waits
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .record_guardian_handoff(recipient);
    }
}

pub(crate) async fn emit_sub_agent_activity(
    session: &crate::session::session::Session,
    turn: &crate::session::turn_context::TurnContext,
    item: SubAgentActivityItem,
) {
    let item = TurnItem::SubAgentActivity(item);
    session.emit_turn_item_started(turn, &item).await;
    session.emit_turn_item_completed(turn, item).await;
}

#[tracing::instrument(level = "trace", skip_all)]
pub(crate) async fn emit_inter_agent_communication(
    session: &crate::session::session::Session,
    turn: &crate::session::turn_context::TurnContext,
    call_id: &str,
    tool: CollabAgentTool,
    receiver_thread_id: codex_protocol::ThreadId,
    prompt: String,
) {
    let mut item = CollabAgentToolCallItem {
        id: format!(
            "{}{call_id}",
            codex_protocol::items::INTER_AGENT_COMMUNICATION_ITEM_PREFIX
        ),
        tool,
        status: CollabAgentToolCallStatus::InProgress,
        sender_thread_id: session.thread_id,
        receiver_thread_ids: vec![receiver_thread_id],
        receiver_agents: Vec::new(),
        prompt: Some(prompt),
        model: None,
        reasoning_effort: None,
        agents_states: Default::default(),
    };
    session
        .emit_turn_item_started(turn, &TurnItem::CollabAgentToolCall(item.clone()))
        .await;
    item.status = CollabAgentToolCallStatus::Completed;
    session
        .emit_turn_item_completed(turn, TurnItem::CollabAgentToolCall(item))
        .await;
}

#[cfg(test)]
#[path = "multi_agents_tests.rs"]
mod tests;
