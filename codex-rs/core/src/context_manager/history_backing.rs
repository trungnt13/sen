use codex_history::CodexHarnessMetadata;
use codex_history::ResponseItemEnvelope;
use codex_protocol::ResponseItemIdAllocation;
use codex_protocol::models::ContentItem;
use codex_protocol::models::ReasoningItemContent;
use codex_protocol::models::ResponseItem;
use serde::Deserialize;
use serde::Serialize;
use std::borrow::Cow;
use std::fmt;
use std::ops::Deref;
use std::sync::Arc;
use std::sync::OnceLock;

#[derive(Clone)]
pub(super) enum HistoryBacking {
    Live(Arc<Vec<ResponseItemEnvelope>>),
    Compressed {
        archive: Arc<Archive>,
        materialized: OnceLock<Arc<Vec<ResponseItemEnvelope>>>,
    },
}

pub(super) struct Archive {
    bytes: Box<[u8]>,
    json_len: usize,
    len: usize,
    has_tool_declarations: bool,
    preserved: Vec<ResponseItemEnvelope>,
}

#[derive(Serialize, Deserialize)]
struct StoredEnvelope<'a> {
    item: Cow<'a, ResponseItem>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    metadata: Option<Cow<'a, CodexHarnessMetadata>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    id_allocation: Option<Cow<'a, ResponseItemIdAllocation>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tool_success: Option<bool>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    producer_bounded_tool_audio: bool,
}

impl<'a> StoredEnvelope<'a> {
    fn from_envelope(envelope: &'a ResponseItemEnvelope) -> Option<Self> {
        let item = envelope.item.as_ref();
        // Keep provider JSON (whose input nesting can already be at the decoder limit) and
        // host-only evidence that the Responses wire format does not faithfully round-trip.
        if matches!(
            item,
            ResponseItem::AdditionalTools { .. }
                | ResponseItem::ToolSearchCall { .. }
                | ResponseItem::ToolSearchOutput { .. }
        ) || matches!(item, ResponseItem::Message { content, .. } if content.iter().any(|part|
                matches!(part, ContentItem::OutputText { annotations: Some(annotations), .. } if !annotations.is_empty()) ||
                matches!(part, ContentItem::OutputText { logprobs: Some(logprobs), .. } if !logprobs.is_empty())))
            || item
                .internal_chat_message_metadata_passthrough()
                .is_some_and(|metadata| {
                    metadata.content_token_count.is_some()
                        || metadata.cell_id.is_some()
                        || metadata.executed_tool_calls.is_some()
                        || metadata.tool_calls_complete.is_some()
                })
            || matches!(item, ResponseItem::Reasoning { content: Some(content), .. }
                if !content.iter().any(|part| matches!(part, ReasoningItemContent::ReasoningText { .. })))
        {
            return None;
        }
        let tool_success = match item {
            ResponseItem::FunctionCallOutput { output, .. }
            | ResponseItem::CustomToolCallOutput { output, .. } => output.success,
            _ => None,
        };
        let metadata = envelope.metadata.as_deref();
        Some(Self {
            item: Cow::Borrowed(item),
            metadata: metadata.map(Cow::Borrowed),
            id_allocation: item.id().and_then(|id| id.allocation()).map(Cow::Borrowed),
            tool_success,
            producer_bounded_tool_audio: metadata.is_some_and(|m| m.producer_bounded_tool_audio),
        })
    }

    fn into_envelope(self) -> ResponseItemEnvelope {
        let mut item = self.item.into_owned();
        if let Some(allocation) = self.id_allocation
            && let Some(id) = item.id().cloned()
        {
            item.set_id(Some(id.with_allocation(allocation.into_owned())));
        }
        if let ResponseItem::FunctionCallOutput { output, .. }
        | ResponseItem::CustomToolCallOutput { output, .. } = &mut item
        {
            output.success = self.tool_success;
        }
        ResponseItemEnvelope {
            item: Arc::new(item),
            metadata: self.metadata.map(|metadata| {
                let mut metadata = metadata.into_owned();
                metadata.producer_bounded_tool_audio = self.producer_bounded_tool_audio;
                Box::new(metadata)
            }),
        }
    }
}

impl Archive {
    fn restore(&self) -> anyhow::Result<Arc<Vec<ResponseItemEnvelope>>> {
        let json = zstd::bulk::decompress(&self.bytes, self.json_len)?;
        let stored: Vec<Option<StoredEnvelope<'_>>> = serde_json::from_slice(&json)?;
        let mut preserved = self.preserved.iter();
        let items = stored.into_iter().map(|entry| match entry {
            Some(entry) => Ok(entry.into_envelope()),
            None => preserved
                .next()
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("missing preserved history item")),
        });
        Ok(Arc::new(items.collect::<anyhow::Result<Vec<_>>>()?))
    }
}

impl HistoryBacking {
    pub(super) fn live(items: Vec<ResponseItemEnvelope>) -> Self {
        Self::Live(Arc::new(items))
    }

    pub(super) fn len(&self) -> usize {
        match self {
            Self::Live(items) => items.len(),
            Self::Compressed { archive, .. } => archive.len,
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub(super) fn has_tool_declarations(&self) -> bool {
        match self {
            Self::Live(items) => items
                .iter()
                .any(|item| matches!(item.item.as_ref(), ResponseItem::AdditionalTools { .. })),
            Self::Compressed { archive, .. } => archive.has_tool_declarations,
        }
    }

    pub(super) fn compact(&mut self) {
        let items = match self {
            Self::Live(items) if items.len() >= 16 && Arc::strong_count(items) == 1 => items,
            Self::Live(_) => return,
            Self::Compressed { materialized, .. } => {
                materialized.take();
                return;
            }
        };
        let mut preserved = Vec::new();
        let stored = items
            .iter()
            .map(|item| {
                let entry = StoredEnvelope::from_envelope(item);
                if entry.is_none() {
                    preserved.push(item.clone());
                }
                entry
            })
            .collect::<Vec<_>>();
        let Ok(json) = serde_json::to_vec(&stored) else {
            return;
        };
        if preserved.len() == items.len() {
            return;
        }
        let Ok(bytes) = zstd::bulk::compress(&json, /*level*/ 1) else {
            return;
        };
        if bytes.len() >= json.len() {
            return;
        }
        let archive = Arc::new(Archive {
            bytes: bytes.into_boxed_slice(),
            json_len: json.len(),
            len: items.len(),
            has_tool_declarations: self.has_tool_declarations(),
            preserved,
        });
        *self = Self::Compressed {
            archive,
            materialized: OnceLock::new(),
        };
    }

    pub(super) fn as_arc(&self) -> &Arc<Vec<ResponseItemEnvelope>> {
        match self {
            Self::Live(items) => items,
            Self::Compressed {
                archive,
                materialized,
            } => materialized.get_or_init(|| restore_generated_archive(archive)),
        }
    }

    pub(super) fn into_arc(self) -> Arc<Vec<ResponseItemEnvelope>> {
        match self {
            Self::Live(items) => items,
            Self::Compressed {
                archive,
                materialized,
            } => materialized
                .into_inner()
                .unwrap_or_else(|| restore_generated_archive(&archive)),
        }
    }

    pub(super) fn make_mut(&mut self) -> &mut Vec<ResponseItemEnvelope> {
        if let Self::Compressed {
            archive,
            materialized,
        } = self
        {
            let items = materialized
                .take()
                .unwrap_or_else(|| restore_generated_archive(archive));
            *self = Self::Live(items);
        }
        let Self::Live(items) = self else {
            unreachable!("write promoted history to live backing");
        };
        Arc::make_mut(items)
    }

    pub(super) fn same_items(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Live(left), Self::Live(right)) => Arc::ptr_eq(left, right),
            (Self::Compressed { archive: left, .. }, Self::Compressed { archive: right, .. }) => {
                Arc::ptr_eq(left, right)
            }
            (Self::Live(items), Self::Compressed { materialized, .. })
            | (Self::Compressed { materialized, .. }, Self::Live(items)) => materialized
                .get()
                .is_some_and(|materialized| Arc::ptr_eq(items, materialized)),
        }
    }
}

impl Deref for HistoryBacking {
    type Target = [ResponseItemEnvelope];

    fn deref(&self) -> &Self::Target {
        self.as_arc().as_slice()
    }
}

impl fmt::Debug for HistoryBacking {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Live(items) => items.fmt(f),
            Self::Compressed { archive, .. } => f
                .debug_struct("CompressedHistory")
                .field("len", &archive.len)
                .field("bytes", &archive.bytes.len())
                .finish(),
        }
    }
}

fn restore_generated_archive(archive: &Archive) -> Arc<Vec<ResponseItemEnvelope>> {
    // The compressed bytes are immutable and generated locally. Never substitute empty history.
    match archive.restore() {
        Ok(items) => items,
        Err(error) => panic!("could not restore idle history: {error}"),
    }
}
