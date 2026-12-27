use codex_protocol::openai_models::ToolMessage;
use codex_tools::JsonSchema;
use codex_tools::ResponsesApiTool;
use codex_tools::ToolSpec;
use codex_tools::with_catalog_tool_message;
use std::collections::BTreeMap;

pub(super) fn create_new_context_window_tool(messages: Option<&ToolMessage>) -> ToolSpec {
    let description = "Start a fresh context window without summarizing the old window. Preserve important progress with the recovery tools if available. This does not change files.";
    let tool = ResponsesApiTool {
        name: "new_context".to_string(),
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
