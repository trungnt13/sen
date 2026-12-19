//! Bounded normalized history reused only after a validated rollout checkpoint.

use std::collections::HashMap;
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

const MAX_INDEX_BYTES: usize = 16 * 1024 * 1024;

pub(super) enum HistoryRecord<'a> {
    Prefix(&'a HistoryIndex),
    Window(&'a str, usize),
    Item {
        id: &'a str,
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
    pub(super) items: Vec<IndexedItem>,
    pub(super) by_id: HashMap<String, usize>,
    pub(super) windows: Vec<(String, usize)>,
    bytes: usize,
}

impl HistoryIndex {
    fn fits(&self, scan: &Scan) -> bool {
        self.bytes
            .saturating_add(scan.pending_bytes)
            .saturating_add(scan.window.as_ref().map_or(0, |(id, _)| id.capacity()))
            <= MAX_INDEX_BYTES
    }
}

pub(super) struct IndexedItem {
    pub(super) id: String,
    pub(super) window: String,
    pub(super) item: Arc<Item>,
}

impl LocalBackend {
    #[tracing::instrument(level = "trace", skip_all)]
    pub(super) async fn scan_history<T: Send + 'static>(
        &self,
        thread: ThreadId,
        output: T,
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
            .filter(|cached| cached.thread == thread);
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
                        if index.as_ref().is_some_and(|index| !index.fits(scan)) {
                            *index = None;
                        }
                    }
                    MementoHistoryRecord::Item { id, item } => {
                        if let Some(item) = scan.normalize(item)
                            && let Some((window, _)) = &scan.window
                        {
                            let item = Arc::new(item);
                            visit(
                                output,
                                HistoryRecord::Item {
                                    id: &id,
                                    window,
                                    item: &item,
                                },
                            );
                            if let Some(index) = index {
                                index.bytes += 2 * id.capacity()
                                    + window.capacity()
                                    + item.heap_bytes()
                                    + 2 * size_of::<IndexedItem>()
                                    + 2 * size_of::<(String, usize)>()
                                    + size_of::<Item>()
                                    + 32;
                                index.by_id.insert(id.clone(), index.items.len());
                                index.items.push(IndexedItem {
                                    id,
                                    window: window.clone(),
                                    item,
                                });
                            }
                        }
                        if index.as_ref().is_some_and(|index| !index.fits(scan)) {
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
