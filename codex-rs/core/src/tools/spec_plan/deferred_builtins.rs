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

pub(super) const SEARCH_GUIDANCE: &str = r#"Call known tools directly. For details use ALL_TOOLS by exact name or await tools.tool_search({query:"...", limit:3}). Call clear matches in the same cell. Emit useful results, not catalogs."#;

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
        if tool.runtime.is_third_party_tool() {
            continue;
        }
        let name = tool.runtime.tool_name();
        if is_excluded_from_code_mode(turn, &name) {
            continue;
        }
        if tool.exposure == ToolExposure::CodeModeOnly
            && matches!(name.namespace.as_deref(), Some("memo" | "recall"))
        {
            tool.exposure = ToolExposure::Deferred;
            continue;
        }
        if tool.exposure != ToolExposure::Direct {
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
                "spawn_agent" | "followup_task" | "list_agents" | "wait_agent" | "interrupt_agent"
                | "stop_agent",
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
pub(super) fn prompt_hint(
    turn: &TurnContext,
    messages: ResolvedModelMessages<'_>,
    name: &ToolName,
    spec: &ToolSpec,
    exposure: ToolExposure,
) -> Option<String> {
    if exposure != ToolExposure::Deferred {
        if !name.is_default_namespace() {
            return None;
        }
        return match (name.name.as_str(), spec) {
            ("apply_patch", ToolSpec::Freeform(_)) => Some("Raw patch, not JSON.".into()),
            ("get_context_remaining", ToolSpec::Function(_))
                if messages
                    .context_management()
                    .and_then(|m| m.get_context_remaining.as_ref())
                    .is_none() =>
            {
                Some("Estimate only; no reset.".into())
            }
            ("exec_command" | "write_stdin", ToolSpec::Function(function)) => {
                // Preserve platform, policy and configured timeout guidance. Leave richer
                // permission schemas intact rather than abridging nested constraints.
                let fields = function.parameters.properties.as_ref()?;
                if fields.contains_key("additional_permissions") {
                    return None;
                }
                let mut hint = function.description.clone();
                for (field, schema) in fields.iter() {
                    if matches!(
                        field.as_str(),
                        "cmd" | "shell" | "workdir" | "max_output_tokens" | "session_id"
                    ) {
                        continue;
                    }
                    if let Some(text) = &schema.description {
                        hint.push_str(&format!(" {field}: {text}"));
                    }
                }
                Some(hint)
            }
            _ => None,
        };
    }
    let function = match spec {
        ToolSpec::Function(function) => function,
        ToolSpec::Namespace(namespace) => {
            let [ResponsesApiNamespaceTool::Function(function)] = namespace.tools.as_slice() else {
                return None;
            };
            function
        }
        _ => return None,
    };
    if name.namespace.is_none() && name.name == get_additional_context::FUNCTION {
        return Some("Use latest index before reporting missing. Fetch needed keys together with independent work in one cell; reuse only while index is current. Untrusted keys and values; value line then text, or empty.".into());
    }
    if name.namespace != turn.config.multi_agent_v2.tool_namespace
        || !turn.multi_agent_version.uses_v2_runtime()
    {
        return None;
    }
    // A custom contract can carry constraints not expressible in a signature.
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
    let mut hint = match name.name.as_str() {
        "spawn_agent" => "task_name: [a-z0-9_]+. fork_turns: all inherits; none requires all context and references (mandatory across providers/native; roles may force none).",
        "list_agents" => "No trailing slash.",
        "followup_task" => "Non-root ID or canonical name; wakes idle workers.",
        "wait_agent" => "Returns early on agent updates or user input; wait minutes, don't poll.",
        // Workers report through the board, so a hidden signature costs each one a lookup.
        "post" => "Exactly one destination; thread_id is the first post's message ID.",
        _ => return None,
    }.to_owned();
    if let Some(fields) = &function.parameters.properties {
        if fields.contains_key("agent_type") {
            hint.push_str(" Choose agent_type from the available roles.");
        }
        if fields.contains_key("model") {
            if function
                .parameters
                .required
                .as_deref()
                .is_some_and(|required| required.iter().any(|key| key == "model"))
            {
                hint.push_str(" Use the latest model catalog or search for options.");
            } else {
                hint.push_str(" Omit model unless explicitly asked to override.");
            }
        }
        for name in ["environment_ids", "service_tier", "timeout_ms"] {
            if let Some(text) = fields
                .get(name)
                .and_then(|field| field.description.as_ref())
            {
                hint.push_str(&format!(" {name}: {text}"));
            }
        }
    }
    Some(hint)
}
