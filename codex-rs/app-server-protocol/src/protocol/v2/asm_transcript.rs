use super::McpToolCallResult;
use super::McpToolCallStatus;
use super::ThreadItemPayload;

use crate::JsonSchema;
use crate::TS;
use serde::Deserialize;
use serde::Serialize;

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, JsonSchema, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export_to = "v2/")]
pub struct AsmTranscriptEnableParams {
    pub version: u32,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, JsonSchema, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export_to = "v2/")]
pub struct AsmTranscriptEnableResponse {
    pub version: u32,
    /// Earlier v1 servers do not provide audit counts or live receipts.
    #[serde(default)]
    pub context_audit: bool,
}

impl ThreadItemPayload {
    /// Display only, following the native runtime activity convention. Never dispatch
    /// an MCP request, record a tool result, or expose the underlying note.
    pub fn context_activity(id: String, label: &'static str, read_only_hint: Option<bool>) -> Self {
        Self::McpToolCall {
            id,
            server: "SEN".into(),
            environment_id: None,
            tool: label.into(),
            status: McpToolCallStatus::Completed,
            arguments: serde_json::json!({}),
            app_context: None,
            mcp_app_resource_uri: None,
            mcp_app_ui: None,
            plugin_id: None,
            read_only_hint,
            result: Some(Box::new(McpToolCallResult {
                content: vec![serde_json::json!({"type":"text","text":label})],
                structured_content: None,
                meta: None,
            })),
            error: None,
            duration_ms: None,
        }
    }

    pub fn as_context_activity(&self) -> Option<(&str, &str, Option<bool>)> {
        if let Self::McpToolCall {
            id,
            server,
            tool,
            read_only_hint,
            status: McpToolCallStatus::Completed,
            ..
        } = self
            && server == "SEN"
            && let Some(source) = id.strip_prefix("sen:context:")
        {
            return Some((source, tool, *read_only_hint));
        }
        None
    }
}
