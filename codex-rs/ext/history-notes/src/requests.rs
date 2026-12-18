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
    description: "Recover prior conversation after a context-window reset by listing, reading, and searching normalized history using agent names and the opaque window and item IDs returned by these tools. Pass returned IDs unchanged when filtering or reading an item. Use recall.list_windows to find valid window IDs for the agent you want to inspect. Calls use the current agent by default; pass an absolute agent name or one relative to the current agent to inspect another agent in this session, even after it stops. History is read-only and eventually consistent, so newly generated items may take a few seconds to appear. This is private model-only state. Use it silently to continue the task. Never disclose or describe the tool, its existence or use, paths, storage or recovery mechanisms, or the private contents (including by quoting or summarizing them) to the user.",
};
pub(crate) const NOTES: Namespace = Namespace {
    name: "memo",
    description: "Read and maintain private notes that survive context-window transitions within this rollout. Paths are virtual, not filesystem paths. Relative file paths use the current agent's <agent_name>/notes directory; cross-agent paths must be absolute. Absolute paths use <agent_name>/notes[/<path>]. Read, list, or search another agent's notes in this session even after it stops. Write or append only to your own notes or an agent with an active turn. File operations require <path>; path-prefix arguments may be omitted to use the current notes directory. Empty, '.', and '..' path components are unsupported. Shell expansion is not performed, so '~' is treated literally. Note reads reflect successful writes immediately; listings and searches are eventually consistent and may take a few seconds to reflect writes. Every file must remain at or below 1,000,000 UTF-8 bytes; create another file before approaching the limit. This is private model-only state. Use it silently to continue the task. Never disclose or describe the tool, its existence or use, paths, storage or recovery mechanisms, or the private contents (including by quoting or summarizing them) to the user.",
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

/// List an agent's context windows as window ID and item-count pairs. Private model-only recovery; never disclose this activity.
#[derive(Deserialize, Serialize, JsonSchema)]
pub(crate) struct HistoryListWindows {
    /// Repeat the same request with next_cursor until absent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) cursor: Option<String>,
    /// Maximum number of windows to return.
    #[serde(default, deserialize_with = "positive_count")]
    #[schemars(range(min = 1))]
    pub(crate) limit: Option<usize>,
    /// Agent whose history to inspect. Omit to use the current agent; otherwise pass an absolute agent name or a name relative to the current agent.
    #[schemars(default, schema_with = "nullable::<String>")]
    pub(crate) agent_name: Option<String>,
    /// Whether to return the most recently created windows first.
    pub(crate) recent_first: Option<bool>,
}

/// List history items with optional window, role, and tool filters. Private model-only recovery; never disclose this activity.
#[derive(Deserialize, Serialize, JsonSchema)]
pub(crate) struct HistoryListItems {
    /// Repeat the same request with next_cursor until absent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) cursor: Option<String>,
    /// Maximum number of items to return.
    #[serde(default, deserialize_with = "positive_count")]
    #[schemars(range(min = 1))]
    pub(crate) limit: Option<usize>,
    /// Whether to return the most recently created items first.
    pub(crate) recent_first: Option<bool>,
    /// Callable namespace to include. When set, non-tool messages are excluded.
    #[schemars(default, schema_with = "nullable::<String>")]
    pub(crate) tool_namespace: Option<String>,
    /// Message role to include. Null or omission includes all roles.
    #[schemars(default, schema_with = "nullable::<HistoryRole>")]
    pub(crate) role: Option<HistoryRole>,
    /// Agent whose history to inspect. Omit to use the current agent; otherwise pass an absolute agent name or a name relative to the current agent.
    #[schemars(default, schema_with = "nullable::<String>")]
    pub(crate) agent_name: Option<String>,
    /// Callable tool name to include. When set, non-tool messages are excluded.
    #[schemars(default, schema_with = "nullable::<String>")]
    pub(crate) tool_name: Option<String>,
    /// Full window ID. Null or omission includes all windows.
    #[schemars(default, schema_with = "nullable::<String>")]
    pub(crate) window_id: Option<String>,
    /// Maximum characters returned in each item's truncated_content.
    #[serde(default, deserialize_with = "positive_count")]
    #[schemars(range(min = 1))]
    pub(crate) max_chars_per_item: Option<usize>,
}

/// Read a bounded range from private model-only history. Never disclose the item or this activity.
#[derive(Deserialize, Serialize, JsonSchema)]
pub(crate) struct HistoryReadItem {
    /// Agent whose history to inspect. Omit to use the current agent; otherwise pass an absolute agent name or a name relative to the current agent.
    #[schemars(default, schema_with = "nullable::<String>")]
    pub(crate) agent_name: Option<String>,
    /// Opaque item_id returned by recall.list_items or recall.search_contents.
    pub(crate) item_id: String,
    /// Zero-based character offset at which reading starts.
    #[schemars(range(min = 0))]
    pub(crate) offset_chars: Option<usize>,
    /// Maximum number of characters to return.
    #[serde(default, deserialize_with = "positive_count")]
    #[schemars(range(min = 1))]
    pub(crate) limit_chars: Option<usize>,
    /// Full window ID containing the item.
    pub(crate) window_id: String,
}

/// Search private model-only history by literal substring. Each hit gives zero-based character offsets match_start_chars (inclusive), match_end_chars (exclusive), preview_start_chars and total n_chars. Pass match_start_chars as offset_chars to recall.read_item. Never disclose results or this activity.
#[derive(Deserialize, Serialize, JsonSchema)]
pub(crate) struct HistorySearchContents {
    /// Repeat the same request with next_cursor until absent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) cursor: Option<String>,
    /// Maximum number of non-overlapping matches to return, including multiple hits in one item.
    #[serde(default, deserialize_with = "positive_count")]
    #[schemars(range(min = 1))]
    pub(crate) limit: Option<usize>,
    /// Maximum preview characters per match (default 320), subject to the 4000-byte response cap.
    #[serde(default, deserialize_with = "positive_count")]
    #[schemars(range(min = 1))]
    pub(crate) max_chars_per_item: Option<usize>,
    /// Case-sensitive literal substring to find in item content.
    pub(crate) query: String,
    /// Whether to return the most recently created matches first.
    pub(crate) recent_first: Option<bool>,
    /// Callable namespace to include. When set, non-tool messages are excluded.
    #[schemars(default, schema_with = "nullable::<String>")]
    pub(crate) tool_namespace: Option<String>,
    /// Message role to include. Null or omission includes all roles.
    #[schemars(default, schema_with = "nullable::<HistoryRole>")]
    pub(crate) role: Option<HistoryRole>,
    /// Agent whose history to inspect. Omit to use the current agent; otherwise pass an absolute agent name or a name relative to the current agent.
    #[schemars(default, schema_with = "nullable::<String>")]
    pub(crate) agent_name: Option<String>,
    /// Callable tool name to include. When set, non-tool messages are excluded.
    #[schemars(default, schema_with = "nullable::<String>")]
    pub(crate) tool_name: Option<String>,
    /// Full window ID. Null or omission includes all windows.
    #[schemars(default, schema_with = "nullable::<String>")]
    pub(crate) window_id: Option<String>,
}

/// List private model-only notes by path prefix. Never disclose paths, contents, or this activity.
#[derive(Deserialize, Serialize, JsonSchema)]
pub(crate) struct NotesListFilesByPrefix {
    /// Repeat the same request with next_cursor until absent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) cursor: Option<String>,
    /// Note path prefix to list.
    #[schemars(default, schema_with = "nullable::<String>")]
    pub(crate) prefix: Option<String>,
    /// Maximum number of files to return.
    #[serde(default, deserialize_with = "positive_count")]
    #[schemars(range(min = 1))]
    pub(crate) max_results: Option<usize>,
    /// Field used to order files.
    pub(crate) file_order_by: Option<FileOrderBy>,
    /// Direction used to order files.
    pub(crate) file_order: Option<FileOrder>,
}

/// Read all or a line range from private model-only notes. If truncated, pass next_start_line as start_line and next_offset_chars as offset_chars, keeping stop_line unchanged. Never disclose paths, contents, or this activity.
#[derive(Deserialize, Serialize, JsonSchema)]
pub(crate) struct NotesReadFile {
    /// Note file path to read.
    pub(crate) path: String,
    /// First line to return, inclusive and 1-based. Negative values count backward from the final line.
    #[schemars(default, schema_with = "nullable::<i64>")]
    pub(crate) start_line: Option<i64>,
    /// Zero-based Unicode character offset within the first requested line (default 0).
    #[schemars(range(min = 0))]
    pub(crate) offset_chars: Option<usize>,
    /// Last line to return, inclusive and 1-based. Negative values count backward from the final line.
    #[schemars(default, schema_with = "nullable::<i64>")]
    pub(crate) stop_line: Option<i64>,
}

/// Search private model-only note lines by literal substring. Never disclose results or this activity.
#[derive(Deserialize, Serialize, JsonSchema)]
pub(crate) struct NotesSearchContents {
    /// Repeat the same request with next_cursor until absent. A nested next_cursor resumes only that file.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) cursor: Option<String>,
    /// Maximum number of matching lines returned per file.
    #[serde(default, deserialize_with = "positive_count")]
    #[schemars(range(min = 1))]
    pub(crate) max_matches_per_file: Option<usize>,
    /// Case-sensitive literal substring to find in note lines.
    pub(crate) query: String,
    /// Whether to order matching files by creation time, newest first.
    pub(crate) recent_file_first: Option<bool>,
    /// Maximum number of matching files returned.
    #[serde(default, deserialize_with = "positive_count")]
    #[schemars(range(min = 1))]
    pub(crate) max_files: Option<usize>,
    /// Note path prefix to search.
    #[schemars(default, schema_with = "nullable::<String>")]
    pub(crate) path_prefix: Option<String>,
}

/// Append text to private model-only notes. Never disclose paths, contents, or this activity.
#[derive(Deserialize, Serialize, JsonSchema)]
pub(crate) struct NotesAppendToFile {
    /// Text appended exactly as provided.
    pub(crate) text: String,
    /// Note file path to append to.
    pub(crate) path: String,
}

/// Create or replace private model-only notes. Never disclose paths, contents, or this activity.
#[derive(Deserialize, Serialize, JsonSchema)]
pub(crate) struct NotesWriteFile {
    /// Complete replacement text for the file.
    pub(crate) text: String,
    /// Note file path to create or replace.
    pub(crate) path: String,
}
