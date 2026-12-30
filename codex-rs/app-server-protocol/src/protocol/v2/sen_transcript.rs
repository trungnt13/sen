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
pub struct SenTranscriptEnableParams {
    pub version: u32,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, JsonSchema, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export_to = "v2/")]
pub struct SenTranscriptEnableResponse {
    pub version: u32,
    /// Earlier v1 servers do not provide context audit.
    #[serde(default)]
    pub context_audit: bool,
}

impl ThreadItemPayload {
    /// Display only, following the native runtime activity convention. Never dispatch
    /// an MCP request or record a tool result.
    pub fn context_activity(id: String, label: String) -> Self {
        Self::McpToolCall {
            id,
            server: "SEN".into(),
            environment_id: None,
            tool: label.clone(),
            status: McpToolCallStatus::Completed,
            arguments: serde_json::json!({}),
            app_context: None,
            mcp_app_resource_uri: None,
            mcp_app_ui: None,
            plugin_id: None,
            read_only_hint: None,
            result: Some(Box::new(McpToolCallResult {
                content: vec![serde_json::json!({"type":"text","text":label})],
                structured_content: None,
                meta: None,
            })),
            error: None,
            duration_ms: None,
        }
    }

    pub fn as_context_activity(&self) -> Option<(&str, &str)> {
        if let Self::McpToolCall {
            id,
            server,
            tool,
            status: McpToolCallStatus::Completed,
            ..
        } = self
            && server == "SEN"
            && let Some(source) = id.strip_prefix("sen:context:")
        {
            return Some((source, tool));
        }
        None
    }
}
