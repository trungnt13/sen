use super::McpToolCallResult;
use super::McpToolCallStatus;
use super::ThreadItemPayload;

use crate::JsonSchema;
use crate::TS;
use codex_protocol::items::MemoActivity;
use codex_protocol::items::MemoDetail;
use codex_protocol::items::MemoRecord;
use codex_protocol::models::ResponseItem;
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

    /// Project a confirmed note receipt, live or from saved history. Show the note title
    /// and which part was read or how much was written, never its text.
    pub fn from_memo(item: &ResponseItem, memo: MemoRecord) -> Option<Self> {
        #[derive(Deserialize)]
        struct Note {
            path: String,
            start_line: Option<u64>,
            stop_line: Option<u64>,
            total_lines: Option<u64>,
            next_offset_chars: Option<u64>,
        }
        let ResponseItem::FunctionCallOutput {
            call_id: Some(id),
            output,
            ..
        } = item
        else {
            return None;
        };
        let size = |lines: usize, bytes: usize| {
            let unit = if lines == 1 { "line" } else { "lines" };
            if bytes < 1_000 {
                format!("{lines} {unit}, {bytes} B")
            } else {
                format!("{lines} {unit}, {:.1} KB", bytes as f64 / 1_000.0)
            }
        };
        let (mut label, read_only) = match memo.activity {
            MemoActivity::NoteUpdated => {
                let label = match memo.detail {
                    Some(MemoDetail::Write { lines, bytes }) => {
                        format!("✓ Note written ({})", size(lines, bytes))
                    }
                    Some(MemoDetail::Append { lines, bytes }) => {
                        format!("✓ Note appended ({})", size(lines, bytes))
                    }
                    Some(MemoDetail::Read { .. }) | None => "✓ Notes updated".to_string(),
                };
                (label, false)
            }
            MemoActivity::NoteRead => ("✓ Note read".to_string(), true),
            MemoActivity::Requested => return None,
        };
        if let Some(note) = output
            .text_content()
            .and_then(|text| serde_json::from_str::<Note>(text).ok())
        {
            if let (Some(start), Some(stop), Some(total)) =
                (note.start_line, note.stop_line, note.total_lines)
            {
                let range = if start == stop {
                    format!("line {start}")
                } else {
                    format!("lines {start}–{stop}")
                };
                label.push_str(&format!(" ({range} of {total}"));
                if let Some(MemoDetail::Read { offset_chars }) = memo.detail
                    && offset_chars > 0
                {
                    label.push_str(&format!(", from offset {offset_chars}"));
                }
                // Zero means the page ended between lines.
                if let Some(end) = note.next_offset_chars.filter(|end| *end > 0) {
                    label.push_str(&format!(", to offset {end}"));
                }
                label.push(')');
            }
            // Use the file name: "notes" can also be an agent name, so the path does not
            // show where the note directory starts.
            let title = note.path.rsplit('/').next().unwrap_or(&note.path);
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
