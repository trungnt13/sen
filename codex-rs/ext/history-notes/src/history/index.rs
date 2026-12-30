//! Bounded normalized history reused only after a validated rollout checkpoint.

use std::collections::HashMap;
use std::collections::VecDeque;
use std::sync::Arc;

use codex_protocol::ThreadId;
use codex_protocol::ToolName;
use codex_protocol::models::ContentItem;
use codex_protocol::models::FunctionCallOutputContentItem;
use codex_protocol::models::ImageDetail;
use codex_protocol::models::ImageReference;
use codex_protocol::models::ResponseItem;
use codex_protocol::models::function_call_output_content_items_to_text;
use codex_protocol::models::plaintext_agent_message_content;
use codex_protocol::protocol::HistoryPosition;
use codex_rollout::ResponseItemEnvelope;
use codex_rollout::is_rollout_image_reference;
use codex_thread_store::LocalThreadStore;
use codex_thread_store::MementoCheckpoint;
use codex_thread_store::MementoHistoryRecord;
use tokio::sync::Mutex;

use crate::backend::LocalBackend;
use crate::requests::HistoryRole;
use crate::requests::MAX_READ_BYTES;

mod windows;

pub(super) enum HistoryScope {
    Windows,
    Items(Option<ItemId>),
    FromBeginning,
}

pub(super) type Selection = Box<dyn Iterator<Item = usize> + Send>;
type WindowSummary = (Arc<str>, usize);

const MAX_INDEX_BYTES: usize = 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct ItemId(ThreadId, u64);

impl ItemId {
    pub(super) fn rollout(self) -> ThreadId {
        self.0
    }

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
    Window(&'a str, usize),
    Item(&'a Arc<IndexedItem>),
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
    pub(super) items: VecDeque<Arc<IndexedItem>>,
    pub(super) truncated: bool,
    windows: Vec<WindowSummary>,
    unsaved_items: usize,
    // The previous block still covers recent records when the newest
    // clean boundary falls immediately before EOF.
    tail: Option<HistoryPosition>,
    next_tail: Option<HistoryPosition>,
    bytes: usize,
}

impl HistoryIndex {
    fn trim(&mut self, scan: &Scan) -> bool {
        while self
            .bytes
            .saturating_add(scan.pending_bytes)
            .saturating_add(scan.window.as_ref().map_or(0, |(id, _)| id.len()))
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
    pub(super) window: Arc<str>,
    pub(super) item: Item,
}

impl IndexedItem {
    pub(super) fn bytes(&self) -> usize {
        self.window.len()
            + self.item.heap_bytes()
            + size_of::<Self>()
            + 2 * size_of::<Arc<Self>>()
            + 32
    }
}

impl LocalBackend {
    #[tracing::instrument(level = "trace", skip_all)]
    pub(super) async fn scan_history<T: Send + 'static>(
        &self,
        thread: ThreadId,
        scope: HistoryScope,
        output: T,
        select: impl Fn(&T, &HistoryIndex) -> Option<Selection> + Send + 'static,
        mut visit: impl FnMut(&mut T, HistoryRecord<'_>) + Send + 'static,
    ) -> Result<(T, Option<WindowSummary>), String> {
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
        if cached.is_none() && slot.is_some() && !matches!(scope, HistoryScope::FromBeginning) {
            cached = self.load_windows(thread).await;
        }
        if let HistoryScope::Items(anchor) = scope
            && let Some(cache) = &mut cached
            && cache.index.items.is_empty()
            && let Some(start) = cache.index.tail
            && anchor
                .is_none_or(|id| id.0 == start.thread_id && id.1 >= start.end_ordinal_exclusive)
            && let Some((window, _)) = &cache.scan.window
            && let Some(rows) = store
                .read_memento_tail(thread, &cache.checkpoint, start)
                .await
        {
            // The stored window count already includes these items. Replay
            // tool pairs in isolation, then use the usual coverage check.
            let mut scan = Scan {
                window: Some((Arc::clone(window), 0)),
                ..Scan::default()
            };
            for (ordinal, item) in rows {
                if let Some(row) = scan.normalize(ItemId(start.thread_id, ordinal), item) {
                    cache.index.bytes += row.bytes();
                    cache.index.items.push_back(row);
                }
            }
            cache.index.trim(&cache.scan);
        }
        let mut cached = cached
            // Only a truncated suffix needs preflight. Reuse its selection;
            // otherwise select on the blocking worker after validation.
            .and_then(|cached| {
                let rows = if cached.index.truncated {
                    Some(select(&output, &cached.index)?)
                } else {
                    None
                };
                Some((cached, rows))
            });
        let previous = cached.as_ref().map(|(cached, _)| cached.checkpoint.clone());
        let ((output, scan, index), checkpoint) = store
            .scan_memento_history(
                thread,
                codex_thread_store::MementoScan::Recovery(previous),
                (
                    output,
                    Scan::default(),
                    slot.as_ref().map(|_| HistoryIndex::default()),
                ),
                move |(output, scan, index), record| {
                    match record {
                        MementoHistoryRecord::Original(_) => unreachable!("recovery only"),
                        MementoHistoryRecord::Uncached => {
                            drop(cached.take());
                            *index = None;
                        }
                        MementoHistoryRecord::Resume => {
                            if let Some((cached, rows)) = cached.take() {
                                for (id, count) in &cached.index.windows {
                                    visit(output, HistoryRecord::Window(id, *count));
                                }
                                let rows = rows.or_else(|| select(output, &cached.index));
                                for pos in rows.into_iter().flatten() {
                                    visit(output, HistoryRecord::Item(&cached.index.items[pos]));
                                }
                                *scan = cached.scan;
                                *index = Some(cached.index);
                            }
                        }
                        MementoHistoryRecord::Window(id) => {
                            drop(cached.take());
                            if let Some((id, count)) = scan.start_window(id) {
                                visit(output, HistoryRecord::Window(&id, count));
                                if let Some(index) = index {
                                    index.tail = None;
                                    index.next_tail = None;
                                    index.bytes += id.len() + 2 * size_of::<WindowSummary>();
                                    index.windows.push((id, count));
                                }
                            }
                        }
                        MementoHistoryRecord::Item { position, item } => {
                            let clean_start = scan.pending_tools.is_empty();
                            let id = ItemId(position.thread_id, position.end_ordinal_exclusive);
                            if let Some(row) = scan.normalize(id, item) {
                                visit(output, HistoryRecord::Item(&row));
                                if let Some(index) = index {
                                    if clean_start
                                        && index.next_tail.is_none_or(|last| {
                                            last.thread_id != position.thread_id
                                                || position
                                                    .end_ordinal_exclusive
                                                    .saturating_sub(last.end_ordinal_exclusive)
                                                    >= 64
                                        })
                                    {
                                        index.tail = index.next_tail.replace(position);
                                    }
                                    index.unsaved_items += 1;
                                    index.bytes += row.bytes();
                                    index.items.push_back(row);
                                }
                            }
                        }
                    }
                    if index.as_mut().is_some_and(|index| !index.trim(scan)) {
                        *index = None;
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
        let mut snapshot = None;
        if let (Some(mut slot), Some(checkpoint), Some(index)) = (slot, checkpoint, index) {
            let mut cached = CachedHistory {
                thread,
                checkpoint,
                scan,
                index,
            };
            // Batch index updates across appends. Unmatched tool outputs
            // need their calls; wait rather than persisting call IDs or names.
            if cached.index.unsaved_items >= 1024 && cached.scan.pending_tools.is_empty() {
                snapshot = cached.window_snapshot();
                cached.index.unsaved_items = 0;
            }
            *slot = Some(cached);
        }
        // Publish the in-memory result before any best-effort disk I/O.
        if let Some(snapshot) = snapshot {
            self.save_windows(thread, snapshot).await;
        }
        Ok((output, window))
    }
}

#[derive(Default)]
struct Scan {
    window: Option<WindowSummary>,
    pending_tools: HashMap<String, ToolName>,
    // Conservatively charge all inserted strings until the window closes.
    pending_bytes: usize,
}

pub(super) struct Item {
    pub(super) role: HistoryRole,
    pub(super) text: String,
    pub(super) tool: Option<ToolName>,
    pub(super) attachments: Vec<ItemImage>,
}

pub(super) struct ItemImage {
    pub(super) image_url: Arc<str>,
    pub(super) detail: Option<ImageDetail>,
}

impl Item {
    fn heap_bytes(&self) -> usize {
        self.text.capacity()
            + self.tool.as_ref().map_or(0, tool_heap_bytes)
            + self.attachments.capacity() * size_of::<ItemImage>()
            + self
                .attachments
                .iter()
                .map(|image| image.image_url.len())
                .sum::<usize>()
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
    fn start_window(&mut self, id: String) -> Option<WindowSummary> {
        self.pending_tools = HashMap::new();
        self.pending_bytes = 0;
        self.window.replace((id.into(), 0))
    }

    fn remember_tool(&mut self, call_id: String, tool: ToolName) -> Option<ToolName> {
        if is_recovery_call(&tool) {
            return None;
        }
        self.pending_bytes = self.pending_bytes.saturating_add(
            call_id.capacity() + tool_heap_bytes(&tool) + 2 * size_of::<(String, ToolName)>(),
        );
        self.pending_tools.insert(call_id, tool.clone());
        Some(tool)
    }

    fn normalize(&mut self, id: ItemId, item: ResponseItemEnvelope) -> Option<Arc<IndexedItem>> {
        if item
            .metadata
            .as_ref()
            .is_some_and(|meta| meta.compaction_output)
        {
            return None;
        }
        let memento_only_observation = item
            .metadata
            .as_ref()
            .is_some_and(|meta| meta.memento_only_observation);
        let mut tool = None;
        let mut attachments = Vec::new();
        // Bound cached descriptors and inline payloads without loading stored image bytes.
        let mut image_budget = MAX_READ_BYTES - 256;
        let mut attach = |image: &ImageReference, detail: Option<ImageDetail>| {
            if let ImageReference::Inline { image_url } = image
                && (is_rollout_image_reference(image_url.as_bytes())
                    || image_url.starts_with("data:image/") && image_url.contains(";base64,"))
                && let Some(remaining) = image_budget.checked_sub(image_url.len() + 80)
            {
                image_budget = remaining;
                attachments.push(ItemImage {
                    image_url: Arc::clone(image_url),
                    detail,
                });
            }
        };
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
                    .filter_map(|part| {
                        if let ContentItem::InputImage { image, detail } = &part {
                            attach(image, *detail);
                        }
                        part.into_text()
                    });
                let mut text = parts.next().unwrap_or_default();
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
                tool = Some(self.remember_tool(call_id, ToolName::new(namespace, name))?);
                (
                    HistoryRole::Tool,
                    if encrypted_function_args.is_none() {
                        arguments
                    } else {
                        String::new()
                    },
                )
            }
            ResponseItem::CustomToolCall {
                namespace,
                name,
                call_id,
                input,
                encrypted_content,
                ..
            } => {
                tool = Some(self.remember_tool(call_id, ToolName::new(namespace, name))?);
                (
                    HistoryRole::Tool,
                    if encrypted_content.is_none() {
                        input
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
                if memento_only_observation {
                    return None;
                }
                let text = output.text_content().map(str::to_owned).or_else(|| {
                    let content = output.content_items()?;
                    for part in content {
                        if let FunctionCallOutputContentItem::InputImage { image, detail } = part {
                            attach(image, *detail);
                        }
                    }
                    function_call_output_content_items_to_text(content)
                });
                let text = text.or_else(|| (!attachments.is_empty()).then(String::new))?;
                (HistoryRole::Tool, text)
            }
            _ => return None,
        };
        if text.is_empty() && tool.is_none() && attachments.is_empty() {
            return None;
        }
        let (window, count) = self.window.as_mut()?;
        *count += 1;
        Some(Arc::new(IndexedItem {
            id,
            window: Arc::clone(window),
            item: Item {
                role,
                text,
                tool,
                attachments,
            },
        }))
    }
}
