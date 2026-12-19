//! Bounded plaintext recovery from an agent's own recorded context windows.

use std::collections::VecDeque;
use std::sync::Arc;

use codex_protocol::ThreadId;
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

mod index;

pub(crate) use index::HistoryCache;
use index::HistoryIndex;
use index::HistoryRecord;
use index::IndexedItem;
use index::Item;
use index::ItemId;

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
        let (mut page, current_window) = self
            .scan_history(
                thread,
                page,
                |_, _| true,
                |page, record| match record {
                    HistoryRecord::Prefix(index) => {
                        for (id, count) in &index.windows {
                            page.push(id, || json!({"window_id": id, "item_count": count}));
                        }
                    }
                    HistoryRecord::Window(id, count) => {
                        page.push(id, || json!({"window_id": id, "item_count": count}));
                    }
                    HistoryRecord::Item { .. } => {}
                },
            )
            .await?;
        if let Some((id, count)) = current_window {
            page.push(&id, || json!({"window_id": id, "item_count": count}));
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
        let item_id = ItemId::parse(&item_id).ok_or("History item not found in this window")?;
        let (found, _) = self
            .scan_history(
                thread,
                /*output*/ None,
                move |_, index| index.items.iter().any(|row| row.id == item_id),
                move |found, record| match record {
                    HistoryRecord::Prefix(index) => {
                        if let Some(indexed) =
                            index.items.iter().rev().find(|row| row.id == item_id)
                            && indexed.window == window_id
                        {
                            *found = Some(Arc::clone(&indexed.item));
                        }
                    }
                    HistoryRecord::Item { id, window, item }
                        if id == item_id && window == window_id =>
                    {
                        *found = Some(Arc::clone(item));
                    }
                    HistoryRecord::Window(..) | HistoryRecord::Item { .. } => {}
                },
            )
            .await?;
        let item = found.ok_or("History item not found in this window")?;
        let text = &item.text;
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
            stop,
            page,
            query,
            filter,
            preview_chars,
            budget,
            deferred: VecDeque::new(),
            deferred_bytes: 0,
        };
        let (mut items, _) = self
            .scan_history(
                thread,
                items,
                ItemPage::covered,
                move |items, record| match record {
                    HistoryRecord::Prefix(index) => items.replay(index),
                    HistoryRecord::Item { id, window, item }
                        if !items.complete() && items.filter.matches(window, item) =>
                    {
                        items.push(id, window, Arc::clone(item));
                    }
                    HistoryRecord::Window(..) | HistoryRecord::Item { .. } => {}
                },
            )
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
    stop: tokio::sync::oneshot::Sender<()>,
    page: Page,
    query: Option<String>,
    filter: Filter,
    preview_chars: usize,
    budget: TruncationPolicy,
    deferred: VecDeque<(usize, IndexedItem)>,
    deferred_bytes: usize,
}

impl ItemPage {
    fn complete(&self) -> bool {
        if self.page.recent_first {
            self.page.anchor_seen
        } else {
            self.page.rows.len() > self.page.limit
        }
    }

    fn anchor_position(&self, index: &HistoryIndex) -> Option<usize> {
        let anchor = self.page.anchor.as_deref()?;
        let id = if self.query.is_some() {
            anchor.rsplit_once('@')?.0
        } else {
            anchor
        };
        let id = ItemId::parse(id)?;
        index.items.iter().rposition(|row| row.id == id)
    }

    fn candidate(&self, row: &IndexedItem) -> bool {
        self.filter.matches(&row.window, &row.item)
            && self
                .query
                .as_ref()
                .is_none_or(|query| row.item.text.contains(query))
    }

    fn covered(&self, index: &HistoryIndex) -> bool {
        let end = match self.anchor_position(index) {
            Some(pos) => pos,
            None if self.page.anchor.is_some() => return false,
            None => index.items.len(),
        };
        if !self.page.recent_first {
            return self.page.anchor.is_some();
        }
        index
            .items
            .range(..end)
            .rev()
            .filter(|row| self.candidate(row))
            .nth(self.page.limit)
            .is_some()
    }

    fn replay(&mut self, index: &HistoryIndex) {
        let anchor = self.anchor_position(index);
        if self.page.recent_first {
            let end = anchor.unwrap_or(index.items.len());
            let mut candidates: Vec<_> = index
                .items
                .range(..end)
                .rev()
                .filter(|row| self.candidate(row))
                .take(self.page.limit + 1)
                .collect();
            candidates.reverse();
            for row in candidates {
                self.push(row.id, &row.window, Arc::clone(&row.item));
            }
        }
        if let Some(row) = anchor.map(|pos| &index.items[pos])
            && self.filter.matches(&row.window, &row.item)
        {
            self.push(row.id, &row.window, Arc::clone(&row.item));
        }
        if !self.page.recent_first && (self.page.anchor.is_none() || self.page.anchor_seen) {
            for row in index.items.range(anchor.map_or(0, |pos| pos + 1)..) {
                if self.complete() {
                    break;
                }
                if self.filter.matches(&row.window, &row.item) {
                    self.push(row.id, &row.window, Arc::clone(&row.item));
                }
            }
        }
    }

    fn push(&mut self, id: ItemId, window: &str, item: Arc<Item>) {
        let mut defer = self.page.recent_first;
        if let Some(query) = self.query.as_deref() {
            let anchor_item = self
                .page
                .anchor
                .as_deref()
                .and_then(|anchor| anchor.rsplit_once('@'))
                .is_some_and(|(key, _)| key == id.to_string());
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
        let row = IndexedItem {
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
            let bytes = size_of::<ItemId>() + row.window.capacity() + row.item.heap_bytes();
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
            if self.stop.is_closed() {
                break;
            }
            self.render(row);
        }
        self.deferred_bytes = 0;
    }

    fn render(&mut self, IndexedItem { id, window, item }: IndexedItem) {
        let id = id.to_string();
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
        row["n_chars"] = json!(n_chars);
        for (byte, hit) in hits {
            let key = format!("{id}@{hit}");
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

    fn push(&mut self, id: &str, row: impl FnOnce() -> Value) {
        if self.accepts(id) && (self.recent_first || self.rows.len() <= self.limit) {
            self.retain(id.to_owned(), row());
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
