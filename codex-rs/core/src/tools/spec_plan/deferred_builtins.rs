//! Keep routing cues in the search declaration, including for flat tools which
//! have no entry in the deferred namespace inventory.

use super::code_mode_only_strict_3p_tools;
use super::is_excluded_from_code_mode;
use crate::session::turn_context::TurnContext;
use crate::tools::registry::ToolExposure;
use crate::tools::registry::ToolRegistry;
use codex_message_board::MessageBoardTool;
use codex_protocol::openai_models::ModelInfo;
use codex_tools::TOOL_SEARCH_TOOL_NAME;

pub(super) fn apply(
    turn: &TurnContext,
    model: &ModelInfo,
    registry: &mut ToolRegistry,
) -> Vec<&'static str> {
    // Earlier client tools (e.g. "tool-search") win normalized JavaScript
    // bindings even when they do not own the wire name.
    let strict = code_mode_only_strict_3p_tools(turn, model);
    if registry.entries().any(|tool| {
        if !tool.exposure.is_available_in_code_mode() || !tool.runtime.is_third_party_tool() {
            return false;
        }
        let name = tool.runtime.tool_name();
        let key = codex_tools::code_mode_name_for_tool_name(&name);
        codex_code_mode::normalize_code_mode_identifier(&key) == TOOL_SEARCH_TOOL_NAME
            && (strict || !is_excluded_from_code_mode(turn, &name))
    }) {
        return Vec::new();
    }

    let mut hints = Vec::new();
    for tool in registry.entries_mut() {
        if tool.exposure != ToolExposure::Direct || tool.runtime.is_third_party_tool() {
            continue;
        }
        let name = tool.runtime.tool_name();
        if is_excluded_from_code_mode(turn, &name) {
            continue;
        }
        let agent_namespace = name.namespace == turn.config.multi_agent_v2.tool_namespace;
        let hint = match (name.namespace.as_deref(), name.name.as_str()) {
            (None, "list_mcp_resources" | "list_mcp_resource_templates" | "read_mcp_resource") => {
                "Search for MCP resources to list or read server resources and templates."
            }
            (Some("web"), "run") | (None, "web_run") => {
                "Honor explicit requests to browse or not to browse. Otherwise skip browsing when supplied material suffices. Use web search for current, uncertain, high-stakes or specialized facts, costly recommendations, official documentation, sources, external research and visual assets. Read its instructions before use."
            }
            (
                _,
                "spawn_agent" | "followup_task" | "list_agents" | "interrupt_agent" | "stop_agent",
            ) if agent_namespace && tool.is_trusted => {
                if turn.config.child_spawn_depth(&turn.session_source).is_ok() {
                    "Search for agent management tools to list, spawn, follow up with or stop agents."
                } else {
                    "Search for agent management tools to list, follow up with or stop agents."
                }
            }
            (_, member)
                if agent_namespace
                    && MessageBoardTool::DISCUSSION
                        .iter()
                        .any(|tool| tool.name() == member) =>
            {
                "Search for message board tools for channels, posts, threads and subscriptions."
            }
            _ => continue,
        };
        tool.exposure = ToolExposure::Deferred;
        if !hints.contains(&hint) {
            hints.push(hint);
        }
    }
    hints
}
