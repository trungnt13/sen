use crate::session::token_budget::ContextWindowAction;
use codex_protocol::openai_models::ToolMessage;
use codex_tools::JsonSchema;
use codex_tools::ResponsesApiTool;
use codex_tools::ToolSpec;
use codex_tools::with_catalog_tool_message;
use std::collections::BTreeMap;

pub(super) fn create_new_context_window_tool(
    action: ContextWindowAction,
    messages: Option<&ToolMessage>,
) -> ToolSpec {
    let description = match action {
        ContextWindowAction::ResetWithNotes => {
            "Start a fresh context window. This discards the active conversation and any existing summary without making a new summary. Save important details in notes first. This does not change files."
        }
        ContextWindowAction::Summarize => {
            "Summarize earlier conversation to free space and continue the task. When context is low, finish without summarizing if the remaining work and final answer fit. Otherwise, summarize at a natural break before a long step or large tool result. This takes time and may omit details, so preserve critical facts first."
        }
    };
    let tool = ResponsesApiTool {
        name: action.tool_name().to_string(),
        description: String::new(),
        strict: false,
        defer_loading: None,
        parameters: JsonSchema::object(BTreeMap::new(), /*required*/ None, Some(false.into())),
        output_schema: None,
    };
    let mut tool = with_catalog_tool_message(tool, messages);
    tool.description = description.to_string();
    ToolSpec::Function(tool)
}
