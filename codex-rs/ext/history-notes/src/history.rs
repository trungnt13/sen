//! Bounded plaintext recovery from an agent's own recorded context windows.

use std::collections::VecDeque;
use std::sync::Arc;

use codex_protocol::ThreadId;
use codex_rollout::is_rollout_image_reference;
use codex_rollout::read_rollout_image_data_url;
use codex_thread_store::LocalThreadStore;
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
use crate::requests::MAX_BROWSE_BYTES;
use crate::requests::MAX_READ_BYTES;
use crate::responses::HistoryImage;
use crate::responses::HistoryImageType;
use crate::responses::HistoryMatch;
use crate::responses::HistoryReadItemResult;
use crate::responses::ItemPreview;
use crate::responses::Window;

mod index;

pub(crate) use index::HistoryCache;
use index::HistoryIndex;
use index::HistoryRecord;
use index::HistoryScope;
use index::IndexedItem;
use index::Item;
use index::ItemId;
use index::Selection;

const MAX_QUERY_BYTES: usize = 4_000;
const MAX_PAGE_ITEMS: usize = 40;
const MAX_PREVIEW_CHARS: usize = 1_000;
const MAX_DEFERRED_ITEM_BYTES: usize = 1_024 * 1_024;

impl Handle<HistoryListWindows> for LocalBackend {
    type Output = Value;

    async fn handle(
        &self,
        budget: TruncationPolicy,
        input: HistoryListWindows,
        _call_id: &str,
    ) -> Result<Value, String> {
        let thread = self.history_target(input.agent_name.as_deref()).await?;
        let page = Page::new(thread, input.cursor, input.limit, input.recent_first)?;
        let (mut page, current_window) = self
            .scan_history(
                thread,
                HistoryScope::Windows,
                page,
                |_, _| Some(Box::new(std::iter::empty())),
                |page, record| {
                    if let HistoryRecord::Window(id, count) = record {
                        page.push_window(id, count);
                    }
                },
            )
            .await?;
        if let Some((id, count)) = current_window {
            page.push_window(&id, count);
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
        _call_id: &str,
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
        _call_id: &str,
    ) -> Result<Value, String> {
        if input.query.is_empty() || input.query.len() > MAX_QUERY_BYTES {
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
        _call_id: &str,
    ) -> Result<Value, String> {
        let thread = self.history_target(input.agent_name.as_deref()).await?;
        let HistoryReadItem {
            window_id,
            item_id,
            offset_chars,
            limit_chars,
            ..
        } = input;
        let item_id = ItemId::parse(&item_id).ok_or("History item not found in this window")?;
        let (found, _) = self
            .scan_history(
                thread,
                HistoryScope::Items(Some(item_id)),
                /*output*/ None,
                move |_, index| {
                    index
                        .items
                        .iter()
                        .rposition(|row| row.id == item_id)
                        .map(|pos| Box::new(std::iter::once(pos)) as Selection)
                },
                move |found, record| {
                    if let HistoryRecord::Item(row) = record
                        && row.id == item_id
                        && row.window.as_ref() == window_id
                    {
                        *found = Some(Arc::clone(row));
                    }
                },
            )
            .await?;
        let row = found.ok_or("History item not found in this window")?;
        let text = &row.item.text;
        let n_chars = text.chars().count();
        let offset = offset_chars.unwrap_or_default().min(n_chars);
        let start = text
            .char_indices()
            .nth(offset)
            .map_or(text.len(), |(byte, _)| byte);
        let max = limit_chars.unwrap_or(MAX_READ_BYTES).min(n_chars - offset);
        let budget = budget.byte_budget().min(MAX_READ_BYTES);
        let render = |count, attachments| {
            json!(HistoryReadItemResult {
                content: text[start..].chars().take(count).collect(),
                n_chars,
                next_offset_chars: offset + count,
                attachments,
            })
        };
        let attachments = if offset == 0 && !row.item.attachments.is_empty() {
            let text_bytes = render(usize::from(max > 0), Vec::new()).to_string().len();
            self.read_history_attachments(thread, &row, budget.saturating_sub(text_bytes))
                .await
        } else {
            Vec::new()
        };
        fit_chars(max, budget, |count| render(count, attachments.clone()))
            .ok_or_else(|| "History output budget is too small".into())
    }
}

// Measure serialized JSON, including escapes and changing offset widths. Try the
// requested range first, then find the longest prefix that fits without stalling.
fn fit_chars(max: usize, budget: usize, render: impl Fn(usize) -> Value) -> Option<Value> {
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
    async fn read_history_attachments(
        &self,
        thread: ThreadId,
        row: &IndexedItem,
        mut remaining: usize,
    ) -> Vec<HistoryImage> {
        let source = async {
            if !row
                .item
                .attachments
                .iter()
                .any(|image| is_rollout_image_reference(image.image_url.as_bytes()))
            {
                return None;
            }
            let manager = self.manager.upgrade()?;
            let store = manager.thread_store();
            let store = store.as_any().downcast_ref::<LocalThreadStore>()?;
            store.memento_image_source(thread, row.id.rollout()).await
        };
        let mut attachments = Vec::new();
        if remaining <= r#","attachments":[]"#.len() {
            return attachments;
        }
        let source = source.await;
        for image in &row.item.attachments {
            let overhead = if attachments.is_empty() {
                r#","attachments":[]"#.len()
            } else {
                1 // Separator between two attachments.
            };
            let limit = remaining.saturating_sub(overhead);
            let image_url = if is_rollout_image_reference(image.image_url.as_bytes()) {
                let Some((db, owner)) = &source else { continue };
                let Ok(Some(url)) =
                    read_rollout_image_data_url(db, *owner, &image.image_url, limit).await
                else {
                    continue;
                };
                url
            } else if image.image_url.len() <= limit {
                Arc::clone(&image.image_url)
            } else {
                continue;
            };
            let attachment = HistoryImage {
                r#type: HistoryImageType::InputImage,
                image_url,
                detail: image.detail,
            };
            if let Some(rest) = limit.checked_sub(json!(&attachment).to_string().len()) {
                attachments.push(attachment);
                remaining = rest;
            }
        }
        attachments
    }

    async fn history_target(&self, agent_name: Option<&str>) -> Result<ThreadId, String> {
        match agent_name {
            Some(agent_name) => self
                .resolve(agent_name)
                .await?
                .ok_or_else(|| "No such agent in this session".into()),
            None => Ok(self.thread),
        }
    }

    async fn history_items(
        &self,
        thread: ThreadId,
        page: Page,
        filter: Filter,
        query: Option<String>,
        preview_chars: usize,
        budget: TruncationPolicy,
    ) -> Result<Value, String> {
        let (stop, keep_running) = tokio::sync::oneshot::channel::<()>();
        let items = ItemPage {
            anchor_item: page
                .anchor
                .as_deref()
                .and_then(|anchor| ItemId::parse(anchor.split('@').next()?)),
            stop,
            page,
            query,
            filter,
            preview_chars,
            budget,
            deferred: VecDeque::new(),
            deferred_bytes: 0,
        };
        let scope = if items.page.recent_first || items.anchor_item.is_some() {
            HistoryScope::Items(items.anchor_item)
        } else {
            HistoryScope::FromBeginning
        };
        let (mut items, _) = self
            .scan_history(thread, scope, items, ItemPage::select, |items, record| {
                if let HistoryRecord::Item(row) = record {
                    items.push(row);
                }
            })
            .await?;
        // Dense queries can still require scanning a full page of large bodies.
        let result = tokio::task::spawn_blocking(move || {
            items.flush();
            items.page.finish("items", budget)
        })
        .await
        .map_err(|_| "History rendering failed")?;
        drop(keep_running);
        result
    }
}

struct ItemPage {
    anchor_item: Option<ItemId>,
    stop: tokio::sync::oneshot::Sender<()>,
    page: Page,
    query: Option<String>,
    filter: Filter,
    preview_chars: usize,
    budget: TruncationPolicy,
    deferred: VecDeque<Arc<IndexedItem>>,
    deferred_bytes: usize,
}

impl ItemPage {
    // Each matching record contributes at least one hit. Keep a page plus
    // lookahead and replay the cursor item separately for exact hit offsets.
    fn select(&self, index: &HistoryIndex) -> Option<Selection> {
        let anchor = self
            .anchor_item
            .and_then(|id| index.items.iter().rposition(|row| row.id == id));
        if index.truncated && self.page.anchor.is_some() && anchor.is_none() {
            return None;
        }
        if !self.page.recent_first {
            // One record may fill the page. Let push stop searching once full.
            if index.truncated && anchor.is_none() {
                return None;
            }
            return Some(Box::new(anchor.unwrap_or(0)..index.items.len()));
        }
        let end = anchor.unwrap_or(index.items.len());
        let mut rows: Vec<_> = (0..end)
            .rev()
            .filter(|&pos| {
                let row = &index.items[pos];
                self.filter.matches(&row.window, &row.item)
                    && self
                        .query
                        .as_ref()
                        .is_none_or(|query| row.item.text.contains(query))
            })
            .take(self.page.limit + 1)
            .collect();
        if index.truncated && rows.len() <= self.page.limit {
            return None;
        }
        rows.reverse();
        rows.extend(anchor);
        Some(Box::new(rows.into_iter()))
    }

    fn push(&mut self, row: &Arc<IndexedItem>) {
        if (self.page.recent_first && self.page.anchor_seen)
            || (!self.page.recent_first && self.page.rows.len() > self.page.limit)
            || !self.filter.matches(&row.window, &row.item)
        {
            return;
        }
        let IndexedItem { id, item, .. } = row.as_ref();
        let mut defer = self.page.recent_first;
        if let Some(query) = self.query.as_deref() {
            let anchor_item = self.anchor_item == Some(*id);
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
        } else if self.page.anchor.is_some() && !self.page.accepts(&id.to_string()) {
            return;
        }
        if defer {
            // Each queued item has at least one accepted row, so the oldest item
            // cannot survive a full page plus lookahead from newer items.
            if self.deferred.len() > self.page.limit
                && let Some(old) = self.deferred.pop_front()
            {
                self.deferred_bytes -= old.bytes();
            }
            let bytes = row.bytes();
            if bytes <= MAX_DEFERRED_ITEM_BYTES - self.deferred_bytes {
                self.deferred_bytes += bytes;
                self.deferred.push_back(Arc::clone(row));
                return;
            }
        }
        self.flush();
        self.render(row);
    }

    fn flush(&mut self) {
        while let Some(row) = self.deferred.pop_front() {
            if self.stop.is_closed() {
                break;
            }
            self.render(&row);
        }
        self.deferred_bytes = 0;
    }

    fn render(&mut self, IndexedItem { id, window, item }: &IndexedItem) {
        let id = id.to_string();
        let mut row = ItemPreview {
            item_id: id.clone(),
            window_id: Arc::clone(window),
            role: item.role,
            tool_name: item.tool.as_ref().map(|tool| tool.name.clone()),
            tool_namespace: item.tool.as_ref().and_then(|tool| tool.namespace.clone()),
            truncated_content: String::new(),
            truncated: false,
        };
        if let Some(query) = self.query.as_deref() {
            self.page
                .search(&id, row, &item.text, query, self.preview_chars, self.budget);
        } else {
            let limit = self
                .preview_chars
                .min(MAX_PREVIEW_CHARS)
                .min(self.budget.byte_budget() / 4);
            let preview = item.text.chars().take(limit).collect::<String>();
            row.truncated = preview.len() < item.text.len();
            row.truncated_content = preview;
            self.page.retain(id, json!(row));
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
        row: ItemPreview,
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
            if self.anchor.is_some() && !self.accepts(&format!("{id}@{offset}")) {
                continue;
            }
            if hits.len() > self.limit {
                if !self.recent_first {
                    break;
                }
                hits.pop_front();
            }
            hits.push_back((byte, offset));
        }
        if hits.is_empty() {
            return;
        }
        let n_chars = offset + text[previous..].chars().count();
        let width = query.chars().count();
        for (byte, hit) in hits {
            let key = format!("{id}@{hit}");
            // Reserve room for the envelope and a continuation even on a one-hit page.
            let overhead = json!({"items":[], "next_cursor": format!("{}/{}", self.thread, key)})
                .to_string()
                .len();
            let available = budget
                .byte_budget()
                .min(MAX_BROWSE_BYTES)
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
                json!(HistoryMatch {
                    preview: ItemPreview {
                        truncated: start > 0 || content.len() < text.len(),
                        truncated_content: content,
                        ..row.clone()
                    },
                    n_chars,
                    match_start_chars: hit,
                    match_end_chars: hit + width,
                    preview_start_chars: hit - before,
                })
            };
            let preview = fit_chars(preview_chars.min(n_chars), available, render);
            self.retain(key, preview.unwrap_or_else(|| render(1)));
        }
    }

    fn push_window(&mut self, id: &str, count: usize) {
        if self.accepts(id) && (self.recent_first || self.rows.len() <= self.limit) {
            self.retain(
                id.to_owned(),
                json!(Window {
                    window_id: id.to_owned(),
                    item_count: count,
                }),
            );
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
        let budget = budget.byte_budget().min(MAX_BROWSE_BYTES);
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
