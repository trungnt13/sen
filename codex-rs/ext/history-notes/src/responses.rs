//! The local Memento result shapes exposed to Code Mode.

use crate::requests::HistoryRole;
use crate::requests::nullable;
use codex_protocol::models::ImageDetail;
use schemars::JsonSchema;
use serde::Serialize;
use std::sync::Arc;

#[derive(JsonSchema, Serialize)]
pub(crate) struct HistoryListWindowsResult {
    pub(crate) windows: Vec<Window>,
    /// Repeat with this cursor to continue.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) next_cursor: Option<String>,
}

#[derive(JsonSchema, Serialize)]
pub(crate) struct Window {
    pub(crate) window_id: String,
    pub(crate) item_count: usize,
}

#[derive(JsonSchema, Serialize)]
pub(crate) struct HistoryItemsResult<T> {
    pub(crate) items: Vec<T>,
    /// Repeat with this cursor to continue.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) next_cursor: Option<String>,
}

#[derive(Clone, JsonSchema, Serialize)]
pub(crate) struct ItemPreview {
    pub(crate) item_id: String,
    pub(crate) window_id: Arc<str>,
    pub(crate) role: HistoryRole,
    #[schemars(required, schema_with = "nullable::<String>")]
    pub(crate) tool_name: Option<String>,
    #[schemars(required, schema_with = "nullable::<String>")]
    pub(crate) tool_namespace: Option<String>,
    pub(crate) truncated_content: String,
    pub(crate) truncated: bool,
}

#[derive(JsonSchema, Serialize)]
pub(crate) struct HistoryMatch {
    #[serde(flatten)]
    pub(crate) preview: ItemPreview,
    /// Total characters in the item.
    pub(crate) n_chars: usize,
    /// Character offset of the match in the item.
    pub(crate) match_start_chars: usize,
    /// Exclusive character offset of the match end in the item.
    pub(crate) match_end_chars: usize,
    /// Character offset of the displayed preview in the item.
    pub(crate) preview_start_chars: usize,
}

#[derive(JsonSchema, Serialize)]
pub(crate) struct HistoryReadItemResult {
    pub(crate) content: String,
    /// Total characters in the item.
    pub(crate) n_chars: usize,
    /// Continue at this offset if it is less than n_chars.
    pub(crate) next_offset_chars: usize,
    /// Inline images that fit on the first page. Pass an entry to image() to display it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) attachments: Vec<HistoryImage>,
}

#[derive(Clone, JsonSchema, Serialize)]
pub(crate) struct HistoryImage {
    pub(crate) r#type: HistoryImageType,
    pub(crate) image_url: Arc<str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) detail: Option<ImageDetail>,
}

#[derive(Clone, Copy, JsonSchema, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum HistoryImageType {
    InputImage,
}

#[derive(JsonSchema, Serialize)]
pub(crate) struct NoteFiles<T> {
    pub(crate) files: Vec<T>,
    /// Repeat with this cursor to continue, or stop at null.
    #[schemars(required, schema_with = "nullable::<String>")]
    pub(crate) next_cursor: Option<String>,
}

#[derive(JsonSchema, Serialize)]
pub(crate) struct FileMetadata {
    pub(crate) path: String,
    /// Creation time in Unix seconds.
    pub(crate) created_at: i64,
    /// Modification time in Unix seconds.
    pub(crate) updated_at: i64,
    pub(crate) size_bytes: i64,
}

#[derive(JsonSchema, Serialize)]
pub(crate) struct NotesReadFileResult {
    pub(crate) path: String,
    pub(crate) text: String,
    pub(crate) total_lines: i64,
    pub(crate) start_line: i64,
    pub(crate) stop_line: i64,
    pub(crate) truncated: bool,
    /// Continue at this start_line with the original stop_line. Null at the end.
    #[schemars(required, schema_with = "nullable::<i64>")]
    pub(crate) next_start_line: Option<i64>,
    /// Character offset within next_start_line. Null at the end.
    #[schemars(required, schema_with = "nullable::<usize>")]
    pub(crate) next_offset_chars: Option<usize>,
}

#[derive(JsonSchema, Serialize)]
pub(crate) struct FileMatches {
    pub(crate) path: String,
    pub(crate) matches: Vec<NoteMatch>,
    /// Continue this file's matches independently of the next page of files.
    #[schemars(required, schema_with = "nullable::<String>")]
    pub(crate) next_cursor: Option<String>,
}

#[derive(JsonSchema, Serialize)]
pub(crate) struct NoteMatch {
    pub(crate) line_number: usize,
    pub(crate) text: String,
    pub(crate) truncated: bool,
}

#[derive(JsonSchema, Serialize)]
pub(crate) struct WriteResult {
    pub(crate) path: String,
}
