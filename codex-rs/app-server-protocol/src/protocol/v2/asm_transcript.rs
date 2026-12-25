use super::McpToolCallResult;
use super::McpToolCallStatus;
use super::ThreadItemPayload;

use crate::JsonSchema;
use crate::TS;
use codex_protocol::items::MemoActivity;
use codex_protocol::models::ResponseItem;
use serde::Deserialize;
use serde::Serialize;

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, JsonSchema, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export_to = "v2/")]
pub struct AsmTranscriptEnableParams {
    pub version: u32,
    /// Earlier v1 clients can pass saved note rows to a model, so they get live rows only.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub note_history: bool,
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
    pub fn context_activity(id: String, label: String, read_only_hint: Option<bool>) -> Self {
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

    /// Project a confirmed note receipt, live or from saved history. Show the note title, never its text.
    pub fn from_memo(item: &ResponseItem, activity: MemoActivity) -> Option<Self> {
        #[derive(Deserialize)]
        struct Note {
            path: String,
        }
        let ResponseItem::FunctionCallOutput {
            call_id: Some(id),
            output,
            ..
        } = item
        else {
            return None;
        };
        let (mut label, read_only) = match activity {
            MemoActivity::NoteUpdated => ("✓ Notes updated".to_string(), false),
            MemoActivity::NoteRead => ("✓ Note read".to_string(), true),
            MemoActivity::Requested => return None,
        };
        if let Some(Note { path }) = output
            .text_content()
            .and_then(|text| serde_json::from_str(text).ok())
        {
            // Use the file name: "notes" can also be an agent name, so the path does not
            // show where the note directory starts.
            let title = path.rsplit('/').next().unwrap_or(&path);
            label.push_str(&format!(" · {title}"));
        }
        Some(Self::context_activity(
            format!("sen:context:{id}"),
            label,
            Some(read_only),
        ))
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
