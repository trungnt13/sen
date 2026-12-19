//! Bounded plaintext recovery from an agent's own recorded context windows.

use std::collections::HashMap;
use std::collections::VecDeque;

use codex_protocol::ThreadId;
use codex_protocol::ToolName;
use codex_protocol::models::ContentItem;
use codex_protocol::models::ResponseItem;
use codex_protocol::models::function_call_output_content_items_to_text;
use codex_protocol::models::plaintext_agent_message_content;
use codex_rollout::ResponseItemEnvelope;
use codex_thread_store::LocalThreadStore;
use codex_thread_store::MementoHistoryRecord;
use codex_utils_output_truncation::TruncationPolicy;
use serde_json::Value;
use serde_json::json;

use crate::backend::Handle;
use crate::backend::LocalBackend;
use crate::requests::HistoryListItems;
use crate::requests::HistoryListWindows;
use crate::requests::HistoryReadItem;
use crate::requests::HistoryRole;
use crate::requests::HistorySearchContents;

const MAX_OUTPUT_BYTES: usize = 4_000;
const MAX_PAGE_ITEMS: usize = 40;
const MAX_PREVIEW_CHARS: usize = 1_000;
const MAX_DEFERRED_ITEM_BYTES: usize = 1_024 * 1_024;

impl Handle<HistoryListWindows> for LocalBackend {
    type Output = Value;

    async fn handle(
        &self,
        budget: TruncationPolicy,
        input: HistoryListWindows,
    ) -> Result<Value, String> {
        let thread = self.history_target(input.agent_name.as_deref()).await?;
        let page = Page::new(thread, input.cursor, input.limit, input.recent_first)?;
        let (mut scan, mut page) = self
            .scan_history(
                thread,
                (Scan::default(), page),
                |(scan, page), record| match record {
                    MementoHistoryRecord::Window(window) => {
                        if let Some((id, count)) = scan.start_window(window) {
                            page.push(&id, json!({"window_id": id, "item_count": count}));
                        }
                    }
                    MementoHistoryRecord::Item { item, .. } => {
                        let _ = scan.normalize(item);
                    }
                },
            )
            .await?;
        if let Some((id, count)) = scan.window.take() {
            page.push(&id, json!({"window_id": id, "item_count": count}));
        }
        page.finish("windows", budget)
    }
}

impl Handle<HistoryListItems> for LocalBackend {
    type Output = Value;

    async fn handle(
        &self,
        budget: TruncationPolicy,
        input: HistoryListItems,
    ) -> Result<Value, String> {
        let thread = self.history_target(input.agent_name.as_deref()).await?;
        let page = Page::new(thread, input.cursor, input.limit, input.recent_first)?;
        self.history_items(
            thread,
            page,
            Filter {
                window: input.window_id,
                role: input.role,
                namespace: input.tool_namespace,
                tool: input.tool_name,
            },
            /*query*/ None,
            input.max_chars_per_item.unwrap_or(320),
            budget,
        )
        .await
    }
}

impl Handle<HistorySearchContents> for LocalBackend {
    type Output = Value;

    async fn handle(
        &self,
        budget: TruncationPolicy,
        input: HistorySearchContents,
    ) -> Result<Value, String> {
        if input.query.is_empty() || input.query.len() > MAX_OUTPUT_BYTES {
            return Err("Search requires a nonempty query of at most 4000 bytes".into());
        }
        let thread = self.history_target(input.agent_name.as_deref()).await?;
        let page = Page::new(thread, input.cursor, input.limit, input.recent_first)?;
        self.history_items(
            thread,
            page,
            Filter {
                window: input.window_id,
                role: input.role,
                namespace: input.tool_namespace,
                tool: input.tool_name,
            },
            Some(input.query),
            input.max_chars_per_item.unwrap_or(320),
            budget,
        )
        .await
    }
}

impl Handle<HistoryReadItem> for LocalBackend {
    type Output = Value;

    async fn handle(
        &self,
        budget: TruncationPolicy,
        input: HistoryReadItem,
    ) -> Result<Value, String> {
        let thread = self.history_target(input.agent_name.as_deref()).await?;
        let HistoryReadItem {
            window_id,
            item_id,
            offset_chars,
            limit_chars,
            ..
        } = input;
        let (_, text) = self
            .scan_history(
                thread,
                (Scan::default(), None),
                move |(scan, found), record| match record {
                    MementoHistoryRecord::Window(window) => {
                        let _ = scan.start_window(window);
                    }
                    MementoHistoryRecord::Item { id, item } => {
                        if let Some(item) = scan.normalize(item)
                            && id == item_id
                            && scan.window.as_ref().is_some_and(|(id, _)| id == &window_id)
                        {
                            *found = Some(item.text);
                        }
                    }
                },
            )
            .await?;
        let text = text.ok_or("History item not found in this window")?;
        let n_chars = text.chars().count();
        let offset = offset_chars.unwrap_or_default().min(n_chars);
        let start = text
            .char_indices()
            .nth(offset)
            .map_or(text.len(), |(byte, _)| byte);
        let max = limit_chars
            .unwrap_or(MAX_OUTPUT_BYTES)
            .min(n_chars - offset);
        fit_chars(max, budget.byte_budget(), |count| {
            let content = text[start..].chars().take(count).collect::<String>();
            json!({"content": content, "n_chars": n_chars, "next_offset_chars": offset + count})
        })
        .ok_or_else(|| "History output budget is too small".into())
    }
}

// Measure serialized JSON, including escapes and changing offset widths. Try the
// requested range first, then find the longest prefix that fits without stalling.
fn fit_chars(max: usize, budget: usize, render: impl Fn(usize) -> Value) -> Option<Value> {
    let budget = budget.min(MAX_OUTPUT_BYTES);
    let mut high = max.min(budget);
    let mut low = usize::from(max > 0);
    let mut count = high;
    let mut best = None;
    while low <= high {
        let value = render(count);
        if value.to_string().len() <= budget {
            best = Some(value);
            low = count + 1;
        } else {
            high = count.checked_sub(1)?;
        }
        count = usize::midpoint(low, high);
    }
    best
}

impl LocalBackend {
    async fn history_target(&self, agent_name: Option<&str>) -> Result<ThreadId, String> {
        match agent_name {
            Some(agent_name) => self
                .resolve(agent_name)
                .await?
                .ok_or_else(|| "No such agent in this session".into()),
            None => Ok(self.thread),
        }
    }

    async fn scan_history<T: Send + 'static>(
        &self,
        thread: ThreadId,
        state: T,
        visit: impl FnMut(&mut T, MementoHistoryRecord) + Send + 'static,
    ) -> Result<T, String> {
        let manager = self.manager.upgrade().ok_or("Session has closed")?;
        let store = manager.thread_store();
        store
            .as_any()
            .downcast_ref::<LocalThreadStore>()
            .ok_or("Local context history is unavailable for this store")?
            .scan_memento_history(thread, state, visit)
            .await
            .map_err(|error| match error {
                codex_thread_store::ThreadStoreError::ThreadNotFound { .. } => {
                    "No saved history for this agent".into()
                }
                _ => "Local context history is incomplete or unreadable".into(),
            })
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "the query owns the parameters used by its blocking scan"
    )]
    async fn history_items(
        &self,
        thread: ThreadId,
        page: Page,
        filter: Filter,
        query: Option<String>,
        preview_chars: usize,
        budget: TruncationPolicy,
    ) -> Result<Value, String> {
        let items = ItemPage {
            page,
            query,
            preview_chars,
            budget,
            deferred: VecDeque::new(),
            deferred_bytes: 0,
        };
        let (_, mut items) = self
            .scan_history(
                thread,
                (Scan::default(), items),
                move |(scan, items), record| match record {
                    MementoHistoryRecord::Window(window) => {
                        let _ = scan.start_window(window);
                    }
                    MementoHistoryRecord::Item { id, item } => {
                        if items.page.recent_first && items.page.anchor_seen
                            || !items.page.recent_first && items.page.rows.len() > items.page.limit
                        {
                            return;
                        }
                        let Some(item) = scan.normalize(item) else {
                            return;
                        };
                        let Some((window, _)) = &scan.window else {
                            return;
                        };
                        if filter.matches(window, &item) {
                            items.push(id, window, item);
                        }
                    }
                },
            )
            .await?;
        items.flush();
        items.page.finish("items", budget)
    }
}

struct ItemPage {
    page: Page,
    query: Option<String>,
    preview_chars: usize,
    budget: TruncationPolicy,
    deferred: VecDeque<(usize, ItemRow)>,
    deferred_bytes: usize,
}

struct ItemRow {
    id: String,
    window: String,
    item: Item,
}

impl ItemPage {
    fn push(&mut self, id: String, window: &str, item: Item) {
        let mut defer = self.page.recent_first;
        if let Some(query) = self.query.as_deref() {
            let anchor_item = self
                .page
                .anchor
                .as_deref()
                .and_then(|anchor| anchor.strip_prefix(id.as_str()))
                .is_some_and(|suffix| suffix.starts_with('@'));
            if !self.page.recent_first
                && !anchor_item
                && self.page.anchor.is_some()
                && !self.page.anchor_seen
            {
                return;
            }
            // Process a hit cursor in its own item, at the exact occurrence.
            defer &= !anchor_item;
            if defer && !item.text.contains(query) {
                return;
            }
        } else if !self.page.accepts(&id) {
            return;
        }
        let row = ItemRow {
            id,
            window: window.to_owned(),
            item,
        };
        if defer {
            // Each queued item has at least one accepted row, so the oldest item
            // cannot survive a full page plus lookahead from newer items.
            if self.deferred.len() > self.page.limit
                && let Some((bytes, _)) = self.deferred.pop_front()
            {
                self.deferred_bytes -= bytes;
            }
            let bytes = row.id.capacity()
                + row.window.capacity()
                + row.item.text.capacity()
                + row.item.tool.as_ref().map_or(0, |tool| {
                    tool.name.capacity() + tool.namespace.as_ref().map_or(0, String::capacity)
                });
            if bytes <= MAX_DEFERRED_ITEM_BYTES - self.deferred_bytes {
                self.deferred_bytes += bytes;
                self.deferred.push_back((bytes, row));
                return;
            }
        }
        self.flush();
        self.render(row);
    }

    fn flush(&mut self) {
        while let Some((_, row)) = self.deferred.pop_front() {
            self.render(row);
        }
        self.deferred_bytes = 0;
    }

    fn render(&mut self, ItemRow { id, window, item }: ItemRow) {
        let mut row = json!({
            "item_id": id, "window_id": window, "role": item.role,
            "tool_name": item.tool.as_ref().map(|tool| &tool.name),
            "tool_namespace": item.tool.as_ref().and_then(|tool| tool.namespace.as_deref()),
        });
        if let Some(query) = self.query.as_deref() {
            self.page
                .search(&id, row, &item.text, query, self.preview_chars, self.budget);
        } else {
            let limit = self
                .preview_chars
                .min(MAX_PREVIEW_CHARS)
                .min(self.budget.byte_budget() / 4);
            let preview = item.text.chars().take(limit).collect::<String>();
            row["truncated"] = json!(preview.len() < item.text.len());
            row["truncated_content"] = Value::String(preview);
            self.page.retain(id, row);
        }
    }
}

struct Filter {
    window: Option<String>,
    role: Option<HistoryRole>,
    namespace: Option<String>,
    tool: Option<String>,
}

impl Filter {
    fn matches(&self, window: &str, item: &Item) -> bool {
        self.window.as_deref().is_none_or(|id| id == window)
            && self.role.is_none_or(|role| role == item.role)
            && self.namespace.as_deref().is_none_or(|namespace| {
                item.tool
                    .as_ref()
                    .and_then(|tool| tool.namespace.as_deref())
                    == Some(namespace)
            })
            && self
                .tool
                .as_deref()
                .is_none_or(|name| item.tool.as_ref().is_some_and(|tool| tool.name == name))
    }
}

struct Page {
    thread: ThreadId,
    anchor: Option<String>,
    anchor_seen: bool,
    recent_first: bool,
    limit: usize,
    rows: VecDeque<(String, Value)>,
}

impl Page {
    fn new(
        thread: ThreadId,
        cursor: Option<String>,
        limit: Option<usize>,
        recent_first: Option<bool>,
    ) -> Result<Self, String> {
        let anchor = cursor
            .map(|cursor| {
                cursor
                    .strip_prefix(&format!("{thread}/"))
                    .map(str::to_owned)
                    .ok_or("Invalid history cursor")
            })
            .transpose()?;
        Ok(Self {
            thread,
            anchor,
            anchor_seen: false,
            recent_first: recent_first.unwrap_or(true),
            limit: limit.unwrap_or(12).min(MAX_PAGE_ITEMS),
            rows: VecDeque::new(),
        })
    }

    fn accepts(&mut self, id: &str) -> bool {
        if self.anchor.as_deref() == Some(id) {
            self.anchor_seen = true;
            return false;
        }
        self.anchor.is_none() || self.anchor_seen != self.recent_first
    }

    fn search(
        &mut self,
        id: &str,
        mut row: Value,
        text: &str,
        query: &str,
        preview_chars: usize,
        budget: TruncationPolicy,
    ) {
        // Keep only a page plus lookahead, even for a frequent single-character query.
        let mut hits = VecDeque::new();
        let mut offset = 0;
        let mut previous = 0;
        for (byte, _) in text.match_indices(query) {
            offset += text[previous..byte].chars().count();
            previous = byte;
            let key = format!("{id}@{offset}");
            if !self.accepts(&key) {
                continue;
            }
            if hits.len() > self.limit {
                if !self.recent_first {
                    break;
                }
                hits.pop_front();
            }
            hits.push_back((key, byte, offset));
        }
        if hits.is_empty() {
            return;
        }
        let n_chars = offset + text[previous..].chars().count();
        let width = query.chars().count();
        row["n_chars"] = json!(n_chars);
        for (key, byte, hit) in hits {
            row["match_start_chars"] = json!(hit);
            row["match_end_chars"] = json!(hit + width);
            // Reserve room for the envelope and a continuation even on a one-hit page.
            let overhead = json!({"items":[], "next_cursor": format!("{}/{}", self.thread, key)})
                .to_string()
                .len();
            let available = budget
                .byte_budget()
                .min(MAX_OUTPUT_BYTES)
                .saturating_sub(overhead);
            let render = |count: usize| {
                let before = hit.min(count.saturating_sub(width) / 2);
                let start = text[..byte]
                    .char_indices()
                    .rev()
                    .take(before)
                    .last()
                    .map_or(byte, |(pos, _)| pos);
                let content = text[start..].chars().take(count).collect::<String>();
                let mut result = row.clone();
                result["preview_start_chars"] = json!(hit - before);
                result["truncated"] = json!(start > 0 || content.len() < text.len());
                result["truncated_content"] = Value::String(content);
                result
            };
            let preview = fit_chars(preview_chars.min(n_chars), available, render);
            self.retain(key, preview.unwrap_or_else(|| render(1)));
        }
    }

    fn push(&mut self, id: &str, row: Value) {
        if self.accepts(id) {
            self.retain(id.to_owned(), row);
        }
    }

    fn retain(&mut self, id: String, row: Value) {
        if self.rows.len() > self.limit {
            if !self.recent_first {
                return;
            }
            self.rows.pop_front();
        }
        self.rows.push_back((id, row));
    }

    fn finish(mut self, key: &str, budget: TruncationPolicy) -> Result<Value, String> {
        if self.anchor.is_some() && !self.anchor_seen {
            return Err("History cursor no longer matches this query".into());
        }
        if self.recent_first {
            self.rows.make_contiguous().reverse();
        }
        let mut count = self.limit.min(self.rows.len());
        let budget = budget.byte_budget().min(MAX_OUTPUT_BYTES);
        loop {
            let mut page = json!({(key): self.rows.iter().take(count).map(|(_, row)| row).collect::<Vec<_>>()});
            if count > 0 && count < self.rows.len() {
                page["next_cursor"] = json!(format!("{}/{}", self.thread, self.rows[count - 1].0));
            }
            if page.to_string().len() <= budget && (count > 0 || self.rows.is_empty()) {
                return Ok(page);
            }
            if count <= 1 {
                return Err("History output budget is too small".into());
            }
            count -= 1;
        }
    }
}

#[derive(Default)]
struct Scan {
    window: Option<(String, usize)>,
    pending_tools: HashMap<String, ToolName>,
}

struct Item {
    role: HistoryRole,
    text: String,
    tool: Option<ToolName>,
}

fn is_recovery_call(tool: &ToolName) -> bool {
    if tool.is_default_namespace() {
        return matches!(tool.name.as_str(), "new_context" | "summarize_context");
    }
    // Older rollouts can contain provider or pre-rename local recovery calls.
    [
        crate::requests::HISTORY.name,
        crate::requests::NOTES.name,
        "context_management",
        "history",
        "notes",
        "local_history",
        "local_notes",
    ]
    .contains(&tool.namespace.as_deref().unwrap_or_default())
}

impl Scan {
    fn start_window(&mut self, id: String) -> Option<(String, usize)> {
        self.pending_tools.clear();
        self.window.replace((id, 0))
    }

    fn normalize(&mut self, item: ResponseItemEnvelope) -> Option<Item> {
        if item
            .metadata
            .as_ref()
            .is_some_and(|meta| meta.compaction_output)
        {
            return None;
        }
        let mut tool = None;
        let (role, text) = match item.into_item() {
            ResponseItem::Message { role, content, .. } => {
                let role = match role.as_str() {
                    "user" => HistoryRole::User,
                    "assistant" => HistoryRole::Assistant,
                    "developer" => HistoryRole::Developer,
                    "system" => HistoryRole::System,
                    _ => return None,
                };
                let text = content
                    .iter()
                    .filter_map(|part| match part {
                        ContentItem::InputText { text } | ContentItem::OutputText { text, .. } => {
                            Some(text.as_str())
                        }
                        ContentItem::InputImage { .. } | ContentItem::InputAudio { .. } => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                (role, text)
            }
            ResponseItem::AgentMessage {
                author,
                recipient,
                content,
                ..
            } => {
                let text = plaintext_agent_message_content(&content)?;
                (
                    HistoryRole::Assistant,
                    format!("Agent {author} → {recipient}: {text}"),
                )
            }
            ResponseItem::FunctionCall {
                namespace,
                name,
                call_id,
                arguments,
                encrypted_function_args,
                ..
            } => {
                let called = ToolName::new(namespace, name);
                if is_recovery_call(&called) {
                    return None;
                }
                self.pending_tools.insert(call_id, called.clone());
                tool = Some(called);
                (
                    HistoryRole::Tool,
                    if encrypted_function_args.is_none() {
                        arguments
                    } else {
                        String::new()
                    },
                )
            }
            ResponseItem::FunctionCallOutput {
                call_id: Some(call_id),
                output,
                ..
            }
            | ResponseItem::CustomToolCallOutput {
                call_id, output, ..
            } => {
                tool = Some(self.pending_tools.remove(&call_id)?);
                let text = output.text_content().map(str::to_owned).or_else(|| {
                    output
                        .content_items()
                        .and_then(function_call_output_content_items_to_text)
                })?;
                (HistoryRole::Tool, text)
            }
            ResponseItem::CustomToolCall {
                namespace,
                name,
                call_id,
                input,
                encrypted_content,
                ..
            } => {
                let called = ToolName::new(namespace, name);
                if is_recovery_call(&called) {
                    return None;
                }
                self.pending_tools.insert(call_id, called.clone());
                tool = Some(called);
                (
                    HistoryRole::Tool,
                    if encrypted_content.is_none() {
                        input
                    } else {
                        String::new()
                    },
                )
            }
            _ => return None,
        };
        if text.is_empty() && tool.is_none() {
            return None;
        }
        if let Some((_, count)) = &mut self.window {
            *count += 1;
        }
        Some(Item { role, text, tool })
    }
}
