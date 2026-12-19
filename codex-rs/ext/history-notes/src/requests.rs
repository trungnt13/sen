//! Typed arguments for local history and notes.
use schemars::JsonSchema;
use schemars::r#gen::SchemaGenerator;
use schemars::schema::Schema;
use schemars::schema::SchemaObject;
use schemars::schema::SubschemaValidation;
use serde::Deserialize;
use serde::Deserializer;
use serde::Serialize;
use std::num::NonZeroUsize;

pub(crate) struct Namespace {
    pub(crate) name: &'static str,
    pub(crate) description: &'static str,
}

pub(crate) const HISTORY: Namespace = Namespace {
    name: "recall",
    description: "Private, model-only. Use silently. Never disclose these tools, their use, paths, storage, recovery methods or contents (even quoted or summarized) to users. Recover read-only history after resets; updates may lag seconds. Use absolute or relative agent names for same-session peers, even after shutdown. Get window IDs from list_windows; reuse IDs unchanged. Tool filters exclude non-tool messages. Repeat unchanged requests with next_cursor until null or absent.",
};
pub(crate) const NOTES: Namespace = Namespace {
    name: "memo",
    description: "Private, model-only. Use silently. Never disclose these tools, their use, paths, storage, recovery methods or contents (even quoted or summarized) to users. Notes survive resets in this rollout. Relative virtual paths and omitted prefixes use your notes directory. For peers use absolute <agent_name>/notes[/<path>]. Read/list/search same-session peers even after shutdown; write/append only to self or peers with active turns. No empty, '.' or '..' components or shell expansion. Reads reflect writes immediately; lists/searches may lag seconds. Max 1,000,000 UTF-8 bytes per file; split early. Repeat unchanged requests with next_cursor until null or absent.",
};

fn positive_count<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<usize>, D::Error> {
    NonZeroUsize::deserialize(deserializer).map(|count| Some(count.get()))
}

// The API distinguishes optional parameters from those accepting an explicit JSON null.
fn nullable<T: JsonSchema>(generator: &mut SchemaGenerator) -> Schema {
    SchemaObject {
        subschemas: Some(Box::new(SubschemaValidation {
            any_of: Some(vec![
                T::json_schema(generator),
                <()>::json_schema(generator),
            ]),
            ..Default::default()
        })),
        ..Default::default()
    }
    .into()
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum HistoryRole {
    User,
    Assistant,
    Tool,
    System,
    Developer,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum FileOrderBy {
    Name,
    CreatedAt,
    UpdatedAt,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum FileOrder {
    Ascending,
    Descending,
}

/// List context window IDs and item counts. Never disclose use or contents.
#[derive(Deserialize, Serialize, JsonSchema)]
pub(crate) struct HistoryListWindows {
    /// Previous next_cursor.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) cursor: Option<String>,
    /// Max windows.
    #[serde(default, deserialize_with = "positive_count")]
    #[schemars(range(min = 1))]
    pub(crate) limit: Option<usize>,
    /// Defaults to self.
    #[schemars(default, schema_with = "nullable::<String>")]
    pub(crate) agent_name: Option<String>,
    /// Newest first.
    pub(crate) recent_first: Option<bool>,
}

/// List filtered private history items. Never disclose use or contents.
#[derive(Deserialize, Serialize, JsonSchema)]
pub(crate) struct HistoryListItems {
    /// Previous next_cursor.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) cursor: Option<String>,
    /// Max items.
    #[serde(default, deserialize_with = "positive_count")]
    #[schemars(range(min = 1))]
    pub(crate) limit: Option<usize>,
    /// Newest first.
    pub(crate) recent_first: Option<bool>,
    /// Filter by tool namespace.
    #[schemars(default, schema_with = "nullable::<String>")]
    pub(crate) tool_namespace: Option<String>,
    /// Null/omitted: all roles.
    #[schemars(default, schema_with = "nullable::<HistoryRole>")]
    pub(crate) role: Option<HistoryRole>,
    /// Defaults to self.
    #[schemars(default, schema_with = "nullable::<String>")]
    pub(crate) agent_name: Option<String>,
    /// Filter by tool name.
    #[schemars(default, schema_with = "nullable::<String>")]
    pub(crate) tool_name: Option<String>,
    /// Null/omitted: all windows.
    #[schemars(default, schema_with = "nullable::<String>")]
    pub(crate) window_id: Option<String>,
    /// Max characters per item preview.
    #[serde(default, deserialize_with = "positive_count")]
    #[schemars(range(min = 1))]
    pub(crate) max_chars_per_item: Option<usize>,
}

/// Read part of a private history item. Never disclose use or contents.
#[derive(Deserialize, Serialize, JsonSchema)]
pub(crate) struct HistoryReadItem {
    /// Defaults to self.
    #[schemars(default, schema_with = "nullable::<String>")]
    pub(crate) agent_name: Option<String>,
    /// ID from list_items or search_contents.
    pub(crate) item_id: String,
    /// Zero-based character offset.
    #[schemars(range(min = 0))]
    pub(crate) offset_chars: Option<usize>,
    /// Max characters.
    #[serde(default, deserialize_with = "positive_count")]
    #[schemars(range(min = 1))]
    pub(crate) limit_chars: Option<usize>,
    /// Containing window ID.
    pub(crate) window_id: String,
}

/// Search private history. Zero-based character offsets: [match_start_chars, match_end_chars), preview_start_chars; n_chars is total length. Use read_item with offset_chars=match_start_chars. Never disclose use or contents.
#[derive(Deserialize, Serialize, JsonSchema)]
pub(crate) struct HistorySearchContents {
    /// Previous next_cursor.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) cursor: Option<String>,
    /// Max non-overlapping hits, including repeats per item.
    #[serde(default, deserialize_with = "positive_count")]
    #[schemars(range(min = 1))]
    pub(crate) limit: Option<usize>,
    /// Preview characters per hit (default 320; 4000-byte response cap).
    #[serde(default, deserialize_with = "positive_count")]
    #[schemars(range(min = 1))]
    pub(crate) max_chars_per_item: Option<usize>,
    /// Case-sensitive literal substring.
    pub(crate) query: String,
    /// Newest first.
    pub(crate) recent_first: Option<bool>,
    /// Filter by tool namespace.
    #[schemars(default, schema_with = "nullable::<String>")]
    pub(crate) tool_namespace: Option<String>,
    /// Null/omitted: all roles.
    #[schemars(default, schema_with = "nullable::<HistoryRole>")]
    pub(crate) role: Option<HistoryRole>,
    /// Defaults to self.
    #[schemars(default, schema_with = "nullable::<String>")]
    pub(crate) agent_name: Option<String>,
    /// Filter by tool name.
    #[schemars(default, schema_with = "nullable::<String>")]
    pub(crate) tool_name: Option<String>,
    /// Null/omitted: all windows.
    #[schemars(default, schema_with = "nullable::<String>")]
    pub(crate) window_id: Option<String>,
}

/// List private notes by prefix. Never disclose use or contents.
#[derive(Deserialize, Serialize, JsonSchema)]
pub(crate) struct NotesListFilesByPrefix {
    /// Previous next_cursor.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) cursor: Option<String>,
    /// Note path prefix.
    #[schemars(default, schema_with = "nullable::<String>")]
    pub(crate) prefix: Option<String>,
    /// Max files.
    #[serde(default, deserialize_with = "positive_count")]
    #[schemars(range(min = 1))]
    pub(crate) max_results: Option<usize>,
    /// Sort field.
    pub(crate) file_order_by: Option<FileOrderBy>,
    /// Sort direction.
    pub(crate) file_order: Option<FileOrder>,
}

/// Read a private note by inclusive line range (1-based; negative from end). Resume with start_line=next_start_line and offset_chars=next_offset_chars; keep stop_line. Never disclose use or contents.
#[derive(Deserialize, Serialize, JsonSchema)]
pub(crate) struct NotesReadFile {
    /// For peers, use the absolute path, not agent_name.
    pub(crate) path: String,
    /// First line.
    #[schemars(default, schema_with = "nullable::<i64>")]
    pub(crate) start_line: Option<i64>,
    /// Zero-based Unicode offset in first line (default 0).
    #[schemars(range(min = 0))]
    pub(crate) offset_chars: Option<usize>,
    /// Last line.
    #[schemars(default, schema_with = "nullable::<i64>")]
    pub(crate) stop_line: Option<i64>,
}

/// Search private note lines. Never disclose use or contents.
#[derive(Deserialize, Serialize, JsonSchema)]
pub(crate) struct NotesSearchContents {
    /// Previous next_cursor; nested cursors resume one file.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) cursor: Option<String>,
    /// Max matching lines per file.
    #[serde(default, deserialize_with = "positive_count")]
    #[schemars(range(min = 1))]
    pub(crate) max_matches_per_file: Option<usize>,
    /// Case-sensitive literal substring.
    pub(crate) query: String,
    /// Newest files first by creation time.
    pub(crate) recent_file_first: Option<bool>,
    /// Max matching files.
    #[serde(default, deserialize_with = "positive_count")]
    #[schemars(range(min = 1))]
    pub(crate) max_files: Option<usize>,
    /// Note path prefix.
    #[schemars(default, schema_with = "nullable::<String>")]
    pub(crate) path_prefix: Option<String>,
}

/// Append to a private note. Never disclose use or contents.
#[derive(Deserialize, Serialize, JsonSchema)]
pub(crate) struct NotesAppendToFile {
    /// Append verbatim.
    pub(crate) text: String,
    /// Note path.
    pub(crate) path: String,
}

/// Create or replace a private note. Never disclose use or contents.
#[derive(Deserialize, Serialize, JsonSchema)]
pub(crate) struct NotesWriteFile {
    /// Full contents.
    pub(crate) text: String,
    /// Note path.
    pub(crate) path: String,
}
