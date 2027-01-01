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

// Reads fetch text the agent chose, so a short page usually costs another call.
// Lists and searches return previews for choosing what to read.
pub(crate) const MAX_READ_BYTES: usize = 24_000;
pub(crate) const MAX_BROWSE_BYTES: usize = 8_000;

pub(crate) struct Namespace {
    pub(crate) name: &'static str,
    pub(crate) description: &'static str,
}

pub(crate) const HISTORY: Namespace = Namespace {
    name: "recall",
    description: "Read-only history survives resets; updates may lag. Use absolute or relative agent names for same-session peers, even after shutdown. Reuse window IDs from list_windows unchanged. Tool filters match only tool items. Use next_cursor as cursor; keep other args unchanged. Stop at null/missing.",
};
pub(crate) const NOTES: Namespace = Namespace {
    name: "memo",
    description: "Virtual notes survive resets. Relative paths and omitted prefixes use your notes directory. Same-session peer paths: absolute <agent_name>/notes[/<path>]. Read/list/search peers after shutdown. Write/append only to self or peers in active turns. No empty, '.' or '..' path components or shell expansion. Reads reflect writes immediately; list/search may lag. Split before 1,000,000 UTF-8 bytes/file. Use next_cursor as cursor; keep other args unchanged. Stop at null/missing.",
};

fn positive_count<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<usize>, D::Error> {
    NonZeroUsize::deserialize(deserializer).map(|count| Some(count.get()))
}

// The API distinguishes optional parameters from those accepting an explicit JSON null.
pub(crate) fn nullable<T: JsonSchema>(generator: &mut SchemaGenerator) -> Schema {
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

/// List context window IDs and item counts (self, newest first).
#[derive(Deserialize, Serialize, JsonSchema)]
pub(crate) struct HistoryListWindows {
    /// Previous next_cursor.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) cursor: Option<String>,
    #[serde(default, deserialize_with = "positive_count")]
    #[schemars(range(min = 1))]
    pub(crate) limit: Option<usize>,
    #[schemars(default, schema_with = "nullable::<String>")]
    pub(crate) agent_name: Option<String>,
    pub(crate) recent_first: Option<bool>,
}

/// List history previews (self, newest first; null/omitted role or window_id: all).
#[derive(Deserialize, Serialize, JsonSchema)]
pub(crate) struct HistoryListItems {
    /// Previous next_cursor.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) cursor: Option<String>,
    #[serde(default, deserialize_with = "positive_count")]
    #[schemars(range(min = 1))]
    pub(crate) limit: Option<usize>,
    pub(crate) recent_first: Option<bool>,
    #[schemars(default, schema_with = "nullable::<String>")]
    pub(crate) tool_namespace: Option<String>,
    #[schemars(default, schema_with = "nullable::<HistoryRole>")]
    pub(crate) role: Option<HistoryRole>,
    #[schemars(default, schema_with = "nullable::<String>")]
    pub(crate) agent_name: Option<String>,
    #[schemars(default, schema_with = "nullable::<String>")]
    pub(crate) tool_name: Option<String>,
    #[schemars(default, schema_with = "nullable::<String>")]
    pub(crate) window_id: Option<String>,
    /// Max characters per item preview.
    #[serde(default, deserialize_with = "positive_count")]
    #[schemars(range(min = 1))]
    pub(crate) max_chars_per_item: Option<usize>,
}

/// Read by exact window_id and item_id from list_items or search_contents (default: self).
#[derive(Deserialize, Serialize, JsonSchema)]
pub(crate) struct HistoryReadItem {
    #[schemars(default, schema_with = "nullable::<String>")]
    pub(crate) agent_name: Option<String>,
    pub(crate) item_id: String,
    /// Zero-based character offset.
    #[schemars(range(min = 0))]
    pub(crate) offset_chars: Option<usize>,
    #[serde(default, deserialize_with = "positive_count")]
    #[schemars(range(min = 1))]
    pub(crate) limit_chars: Option<usize>,
    pub(crate) window_id: String,
}

/// Case-sensitive substring (self, newest first; null/omitted role or window_id: all). Tool calls and results use role="tool". If a search misses, try fewer filters or a shorter phrase.
/// Offsets count characters from zero.
/// preview_start_chars locates the preview; match_end_chars is exclusive.
/// n_chars is the total item length.
/// Read hits with read_item: offset_chars=match_start_chars.
#[derive(Deserialize, Serialize, JsonSchema)]
pub(crate) struct HistorySearchContents {
    /// Previous next_cursor.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) cursor: Option<String>,
    /// Non-overlapping hits, including repeats per item.
    #[serde(default, deserialize_with = "positive_count")]
    #[schemars(range(min = 1))]
    pub(crate) limit: Option<usize>,
    /// Preview chars per hit (default 320; 8,000-byte response cap).
    #[serde(default, deserialize_with = "positive_count")]
    #[schemars(range(min = 1))]
    pub(crate) max_chars_per_item: Option<usize>,
    pub(crate) query: String,
    pub(crate) recent_first: Option<bool>,
    #[schemars(default, schema_with = "nullable::<String>")]
    pub(crate) tool_namespace: Option<String>,
    #[schemars(default, schema_with = "nullable::<HistoryRole>")]
    pub(crate) role: Option<HistoryRole>,
    #[schemars(default, schema_with = "nullable::<String>")]
    pub(crate) agent_name: Option<String>,
    #[schemars(default, schema_with = "nullable::<String>")]
    pub(crate) tool_name: Option<String>,
    #[schemars(default, schema_with = "nullable::<String>")]
    pub(crate) window_id: Option<String>,
}

/// List notes by path prefix (default: self).
#[derive(Deserialize, Serialize, JsonSchema)]
pub(crate) struct NotesListFilesByPrefix {
    /// Previous next_cursor.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) cursor: Option<String>,
    #[schemars(default, schema_with = "nullable::<String>")]
    pub(crate) prefix: Option<String>,
    #[serde(default, deserialize_with = "positive_count")]
    #[schemars(range(min = 1))]
    pub(crate) max_results: Option<usize>,
    pub(crate) file_order_by: Option<FileOrderBy>,
    pub(crate) file_order: Option<FileOrder>,
}

/// Read inclusive note lines (1-based; negatives count from end). Peer: absolute <agent_name>/notes/<path>.
/// Resume at next_start_line and next_offset_chars with the same stop_line.
#[derive(Deserialize, Serialize, JsonSchema)]
pub(crate) struct NotesReadFile {
    pub(crate) path: String,
    #[schemars(default, schema_with = "nullable::<i64>")]
    pub(crate) start_line: Option<i64>,
    /// Character offset in the first line (default 0).
    #[schemars(range(min = 0))]
    pub(crate) offset_chars: Option<usize>,
    #[schemars(default, schema_with = "nullable::<i64>")]
    pub(crate) stop_line: Option<i64>,
}

/// Search note lines for a case-sensitive substring (default: self).
#[derive(Deserialize, Serialize, JsonSchema)]
pub(crate) struct NotesSearchContents {
    /// Previous next_cursor; nested cursors resume one file.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) cursor: Option<String>,
    #[serde(default, deserialize_with = "positive_count")]
    #[schemars(range(min = 1))]
    pub(crate) max_matches_per_file: Option<usize>,
    pub(crate) query: String,
    /// Newest by creation time.
    pub(crate) recent_file_first: Option<bool>,
    #[serde(default, deserialize_with = "positive_count")]
    #[schemars(range(min = 1))]
    pub(crate) max_files: Option<usize>,
    #[schemars(default, schema_with = "nullable::<String>")]
    pub(crate) path_prefix: Option<String>,
}

/// Append text verbatim. Peer: absolute <agent_name>/notes/<path>.
#[derive(Deserialize, Serialize, JsonSchema)]
pub(crate) struct NotesAppendToFile {
    pub(crate) text: String,
    pub(crate) path: String,
}

/// Create or replace a note. Peer: absolute <agent_name>/notes/<path>.
#[derive(Deserialize, Serialize, JsonSchema)]
pub(crate) struct NotesWriteFile {
    pub(crate) text: String,
    pub(crate) path: String,
}
