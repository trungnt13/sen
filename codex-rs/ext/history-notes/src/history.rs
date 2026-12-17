//! Bounded plaintext recovery from an agent's own recorded context windows.

use std::collections::HashMap;
use std::collections::VecDeque;

use codex_protocol::ThreadId;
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
            /*preview_chars*/ 320,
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
        let mut count = limit_chars
            .unwrap_or(4_000)
            .min(n_chars - offset)
            .min(MAX_OUTPUT_BYTES);
        let byte_budget = budget.byte_budget().min(MAX_OUTPUT_BYTES);
        loop {
            let end = text[start..]
                .char_indices()
                .nth(count)
                .map_or(text.len(), |(byte, _)| start + byte);
            let result = json!({"content": &text[start..end], "n_chars": n_chars, "next_offset_chars": offset + count});
            if result.to_string().len() <= byte_budget && (count > 0 || offset == n_chars) {
                return Ok(result);
            }
            if count <= 1 {
                return Err("History output budget is too small".into());
            }
            count /= 2;
        }
    }
}

impl LocalBackend {
    async fn history_target(&self, agent_name: Option<&str>) -> Result<ThreadId, String> {
        match agent_name {
            Some(agent_name) => self.resolve(agent_name).await,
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
        let preview_chars = preview_chars
            .min(MAX_PREVIEW_CHARS)
            .min(budget.byte_budget() / 4);
        let (_, page) = self.scan_history(thread, (Scan::default(), page), move |(scan, page), record| {
            match record {
                MementoHistoryRecord::Window(window) => { let _ = scan.start_window(window); }
                MementoHistoryRecord::Item { id, item } => {
                    let Some(item) = scan.normalize(item) else { return; };
                    let Some((window, _)) = &scan.window else { return; };
                    if !filter.matches(window, &item) { return; }
                    let mut start = 0;
                    if let Some(query) = query.as_deref() {
                        let Some(hit) = item.text.find(query) else { return; };
                        start = item.text.floor_char_boundary(hit.saturating_sub(preview_chars / 2));
                    }
                    let text = &item.text[start..];
                    let end = text.char_indices().nth(preview_chars).map_or(text.len(), |(byte, _)| byte);
                    page.push(&id, json!({
                        "item_id": id, "window_id": window, "role": item.role,
                        "tool_name": item.tool.as_ref().map(|tool| &tool.name),
                        "tool_namespace": item.tool.as_ref().and_then(|tool| tool.namespace.as_deref()),
                        "truncated_content": &text[..end],
                        "truncated": start > 0 || end < text.len(),
                    }));
                }
            }
        }).await?;
        page.finish("items", budget)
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

    fn push(&mut self, id: &str, row: Value) {
        if self.anchor.as_deref() == Some(id) {
            self.anchor_seen = true;
            return;
        }
        if self.anchor.is_some() && self.anchor_seen == self.recent_first {
            return;
        }
        if self.rows.len() > self.limit {
            if !self.recent_first {
                return;
            }
            self.rows.pop_front();
        }
        self.rows.push_back((id.to_owned(), row));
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
    pending_tools: HashMap<String, Tool>,
}

#[derive(Clone)]
struct Tool {
    namespace: Option<String>,
    name: String,
}

struct Item {
    role: HistoryRole,
    text: String,
    tool: Option<Tool>,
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
                if matches!(
                    namespace.as_deref(),
                    Some(
                        "history"
                            | "notes"
                            | "local_notes"
                            | "local_history"
                            | "context_management"
                    )
                ) {
                    return None;
                }
                let called = Tool { namespace, name };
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
                if matches!(
                    namespace.as_deref(),
                    Some(
                        "history"
                            | "notes"
                            | "local_notes"
                            | "local_history"
                            | "context_management"
                    )
                ) {
                    return None;
                }
                let called = Tool { namespace, name };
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
