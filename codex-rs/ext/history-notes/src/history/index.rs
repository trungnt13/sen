//! Bounded normalized history reused only after a validated rollout checkpoint.

use std::collections::HashMap;
use std::collections::VecDeque;
use std::sync::Arc;

use codex_protocol::ThreadId;
use codex_protocol::ToolName;
use codex_protocol::models::ContentItem;
use codex_protocol::models::ResponseItem;
use codex_protocol::models::function_call_output_content_items_to_text;
use codex_protocol::models::plaintext_agent_message_content;
use codex_rollout::ResponseItemEnvelope;
use codex_thread_store::LocalThreadStore;
use codex_thread_store::MementoCheckpoint;
use codex_thread_store::MementoHistoryRecord;
use tokio::sync::Mutex;

use crate::backend::LocalBackend;
use crate::requests::HistoryRole;

const MAX_INDEX_BYTES: usize = 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct ItemId(ThreadId, u64);

impl ItemId {
    pub(super) fn parse(text: &str) -> Option<Self> {
        let (rollout, ordinal) = text.rsplit_once(':')?;
        let id = Self(ThreadId::from_string(rollout).ok()?, ordinal.parse().ok()?);
        (id.to_string() == text).then_some(id)
    }
}

impl std::fmt::Display for ItemId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{}", self.0, self.1)
    }
}

pub(super) enum HistoryRecord<'a> {
    Prefix(&'a HistoryIndex),
    Window(&'a str, usize),
    Item {
        id: ItemId,
        window: &'a str,
        item: &'a Arc<Item>,
    },
}

#[derive(Default)]
pub(crate) struct HistoryCache(Mutex<Option<CachedHistory>>);

struct CachedHistory {
    thread: ThreadId,
    checkpoint: MementoCheckpoint,
    scan: Scan,
    index: HistoryIndex,
}

#[derive(Default)]
pub(super) struct HistoryIndex {
    pub(super) items: VecDeque<IndexedItem>,
    truncated: bool,
    pub(super) windows: Vec<(String, usize)>,
    bytes: usize,
}

impl HistoryIndex {
    fn trim(&mut self, scan: &Scan) -> bool {
        while self
            .bytes
            .saturating_add(scan.pending_bytes)
            .saturating_add(scan.window.as_ref().map_or(0, |(id, _)| id.capacity()))
            > MAX_INDEX_BYTES
        {
            let Some(old) = self.items.pop_front() else {
                return false;
            };
            self.truncated = true;
            self.bytes -= old.bytes();
        }
        true
    }
}

pub(super) struct IndexedItem {
    pub(super) id: ItemId,
    pub(super) window: String,
    pub(super) item: Arc<Item>,
}

impl IndexedItem {
    fn bytes(&self) -> usize {
        self.window.capacity()
            + self.item.heap_bytes()
            + 2 * size_of::<Self>()
            + size_of::<Item>()
            + 32
    }
}

impl LocalBackend {
    #[tracing::instrument(level = "trace", skip_all)]
    pub(super) async fn scan_history<T: Send + 'static>(
        &self,
        thread: ThreadId,
        output: T,
        covers: impl FnOnce(&T, &HistoryIndex) -> bool + Send,
        mut visit: impl FnMut(&mut T, HistoryRecord<'_>) + Send + 'static,
    ) -> Result<(T, Option<(String, usize)>), String> {
        let manager = self.manager.upgrade().ok_or("Session has closed")?;
        let store = manager.thread_store();
        let store = store
            .as_any()
            .downcast_ref::<LocalThreadStore>()
            .ok_or("Local context history is unavailable for this store")?;
        // Parallel readers stream without waiting for the current cache owner.
        let mut slot = self.notes.history_cache.0.try_lock().ok();
        let mut cached = slot
            .as_mut()
            .and_then(|slot| slot.take())
            .filter(|cached| cached.thread == thread)
            // A suffix can answer a query only when omitted rows cannot affect
            // the result, including the lookahead needed for a continuation.
            .filter(|cached| !cached.index.truncated || covers(&output, &cached.index));
        let previous = cached.as_ref().map(|cached| cached.checkpoint.clone());
        let ((output, scan, index), checkpoint) = store
            .scan_memento_history(
                thread,
                previous,
                (
                    output,
                    Scan::default(),
                    slot.as_ref().map(|_| HistoryIndex::default()),
                ),
                move |(output, scan, index), record| match record {
                    MementoHistoryRecord::Uncached => {
                        drop(cached.take());
                        *index = None;
                    }
                    MementoHistoryRecord::Resume => {
                        if let Some(cached) = cached.take() {
                            visit(output, HistoryRecord::Prefix(&cached.index));
                            *scan = cached.scan;
                            *index = Some(cached.index);
                        }
                    }
                    MementoHistoryRecord::Window(id) => {
                        // A cold scan never reuses a rejected checkpoint's prefix.
                        drop(cached.take());
                        if let Some((id, count)) = scan.start_window(id) {
                            visit(output, HistoryRecord::Window(&id, count));
                            if let Some(index) = index {
                                index.bytes += id.capacity() + 2 * size_of::<(String, usize)>();
                                index.windows.push((id, count));
                            }
                        }
                        if index.as_mut().is_some_and(|index| !index.trim(scan)) {
                            *index = None;
                        }
                    }
                    MementoHistoryRecord::Item {
                        rollout_id,
                        ordinal,
                        item,
                    } => {
                        if let Some(item) = scan.normalize(item)
                            && let Some((window, _)) = &scan.window
                        {
                            let id = ItemId(rollout_id, ordinal);
                            let item = Arc::new(item);
                            visit(
                                output,
                                HistoryRecord::Item {
                                    id,
                                    window,
                                    item: &item,
                                },
                            );
                            if let Some(index) = index {
                                let row = IndexedItem {
                                    id,
                                    window: window.clone(),
                                    item,
                                };
                                index.bytes += row.bytes();
                                index.items.push_back(row);
                            }
                        }
                        if index.as_mut().is_some_and(|index| !index.trim(scan)) {
                            *index = None;
                        }
                    }
                },
            )
            .await
            .map_err(|error| match error {
                codex_thread_store::ThreadStoreError::ThreadNotFound { .. } => {
                    "No saved history for this agent"
                }
                _ => "Local context history is incomplete or unreadable",
            })?;
        let window = scan.window.clone();
        if let (Some(mut slot), Some(checkpoint), Some(index)) = (slot, checkpoint, index) {
            *slot = Some(CachedHistory {
                thread,
                checkpoint,
                scan,
                index,
            });
        }
        Ok((output, window))
    }
}

#[derive(Default)]
struct Scan {
    window: Option<(String, usize)>,
    pending_tools: HashMap<String, ToolName>,
    // Conservatively charge all inserted strings until the window closes.
    pending_bytes: usize,
}

pub(super) struct Item {
    pub(super) role: HistoryRole,
    pub(super) text: String,
    pub(super) tool: Option<ToolName>,
}

impl Item {
    pub(super) fn heap_bytes(&self) -> usize {
        self.text.capacity() + self.tool.as_ref().map_or(0, tool_heap_bytes)
    }
}

fn tool_heap_bytes(tool: &ToolName) -> usize {
    tool.name.capacity() + tool.namespace.as_ref().map_or(0, String::capacity)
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
        self.pending_tools = HashMap::new();
        self.pending_bytes = 0;
        self.window.replace((id, 0))
    }

    fn remember_tool(&mut self, call_id: String, tool: ToolName) {
        self.pending_bytes = self.pending_bytes.saturating_add(
            call_id.capacity() + tool_heap_bytes(&tool) + 2 * size_of::<(String, ToolName)>(),
        );
        self.pending_tools.insert(call_id, tool);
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
                let mut parts = Arc::unwrap_or_clone(content)
                    .into_iter()
                    .filter_map(ContentItem::into_text);
                let mut text = parts.next()?;
                for part in parts {
                    text.push('\n');
                    text.push_str(&part);
                }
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
                self.remember_tool(call_id, called.clone());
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
                self.remember_tool(call_id, called.clone());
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
