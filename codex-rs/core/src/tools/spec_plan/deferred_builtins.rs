//! Keep routing cues in the search declaration, including for flat tools which
//! have no entry in the deferred namespace inventory.

use super::code_mode_only_strict_3p_tools;
use super::is_excluded_from_code_mode;
use crate::session::turn_context::TurnContext;
use crate::tools::handlers::get_additional_context;
use crate::tools::registry::ToolExposure;
use crate::tools::registry::ToolRegistry;
use codex_message_board::MessageBoardTool;
use codex_prompts::ResolvedModelMessages;
use codex_protocol::openai_models::ModelInfo;
use codex_tools::ResponsesApiNamespaceTool;
use codex_tools::TOOL_SEARCH_TOOL_NAME;
use codex_tools::ToolName;
use codex_tools::ToolSpec;
use std::sync::Arc;

pub(super) const SEARCH_GUIDANCE: &str = r#"Call known tools directly. For details find the exact name in `ALL_TOOLS` or use `await tools.tool_search({query: "...", limit: 3})` → {tools: [{name, description}]}. Call clear matches in the same cell if you know the arguments. Emit only useful results or the relevant declaration, not catalogs."#;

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
                "Search agent management for details, model options and lifecycle controls."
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

/// Project only winning nested bindings into exec. Search and ALL_TOOLS keep the
/// complete specs, including model choices and role descriptions.
pub(super) fn prompt_spec(
    turn: &TurnContext,
    model: &ModelInfo,
    name: &ToolName,
    spec: &Arc<ToolSpec>,
) -> Option<Arc<ToolSpec>> {
    if name.namespace.is_none() && name.name == get_additional_context::FUNCTION {
        // Already short; keep the value framing and untrusted-data guidance.
        return Some(Arc::clone(spec));
    }
    if name.namespace != turn.config.multi_agent_v2.tool_namespace
        || !turn.multi_agent_version.uses_v2_runtime()
    {
        return None;
    }
    let description = match name.name.as_str() {
        "spawn_agent" => {
            "Use fork_turns=all for parent history or none for a self-contained assignment. Native or cross-provider forks require none; check role details before relying on inheritance. Use lowercase letters, digits and underscores for task_name."
        }
        "list_agents" => {
            "List live agents; omit the prefix or use a path without a trailing slash."
        }
        "followup_task" => {
            "Send work to a non-root agent by ID or canonical name; wakes idle workers."
        }
        _ => return None,
    };
    // A custom contract can carry constraints not expressible in a signature.
    let messages = ResolvedModelMessages::from_model(model);
    if messages
        .multi_agent_tool_description_override(&name.name)
        .is_some()
        || messages
            .multi_agent_tool_parameters_override(&name.name)
            .is_some()
        || (name.name == "spawn_agent" && turn.config.multi_agent_v2.usage_hint_text.is_some())
    {
        return None;
    }
    let mut prompt = spec.as_ref().clone();
    let function = match &mut prompt {
        ToolSpec::Function(function) => function,
        ToolSpec::Namespace(namespace) => {
            let [ResponsesApiNamespaceTool::Function(function)] = namespace.tools.as_mut_slice()
            else {
                return None;
            };
            function
        }
        ToolSpec::ToolSearch { .. } | ToolSpec::WebSearch { .. } | ToolSpec::Freeform(_) => {
            return None;
        }
    };
    function.description = description.into();
    for (field, schema) in function
        .parameters
        .properties
        .iter_mut()
        .flat_map(|p| p.iter_mut())
    {
        match field.as_str() {
            "agent_type" => schema.description = Some("Omit unless requested. Check the full declaration: roles can force none; then include all needed references in message.".into()),
            "model"
                if turn
                    .config
                    .features
                    .enabled(codex_features::Feature::ModelCatalogInContext)
                    && !turn.config.multi_agent_v2.requires_spawn_agent_model() =>
            {
                schema.description = Some("Omit unless explicitly requested.".into());
            }
            "message" | "task_name" | "fork_turns" | "path_prefix" | "target"
            | "reasoning_effort" => schema.description = None,
            _ => {}
        }
    }
    Some(Arc::new(prompt))
}
