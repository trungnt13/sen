use codex_context_fragments::normalize_message_annotations;
use codex_context_fragments::set_annotated_content;
use codex_context_fragments::to_annotated_content;
use codex_history::ResponseItemEnvelope;
use codex_protocol::ResponseItemId;
use codex_protocol::models::ContentItem;
use codex_protocol::models::FunctionCallOutputContentItem;
use codex_protocol::models::FunctionCallOutputPayload;
use codex_protocol::models::ResponseItem;
use codex_protocol::openai_models::InputModality;
use std::collections::HashSet;
use std::sync::Arc;
use uuid::Uuid;

use crate::context::ContextualUserFragment;
use crate::context::UnsupportedMedia;
use crate::context::is_legacy_multi_agent_mode;
use crate::util::error_or_panic;
use tracing::info;

// Changing this value would change model-visible IDs and invalidate prompt caches.
const SYNTHETIC_OUTPUT_ID_NAMESPACE: Uuid = Uuid::from_u128(0x90d38d3e_6a5b_4d52_bfe2_2f1e634bfac4);

// Call IDs are scoped to their output kind. Local shell calls use function outputs.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum PairKey<'a> {
    Function(&'a str),
    Custom(&'a str),
    Search(&'a str),
}

fn call_key(item: &ResponseItem) -> Option<PairKey<'_>> {
    match item {
        ResponseItem::FunctionCall { call_id, .. }
        | ResponseItem::LocalShellCall {
            call_id: Some(call_id),
            ..
        } => Some(PairKey::Function(call_id)),
        ResponseItem::CustomToolCall { call_id, .. } => Some(PairKey::Custom(call_id)),
        ResponseItem::ToolSearchCall {
            call_id: Some(call_id),
            ..
        } => Some(PairKey::Search(call_id)),
        _ => None,
    }
}

fn output_key(item: &ResponseItem) -> Option<PairKey<'_>> {
    match item {
        ResponseItem::FunctionCallOutput {
            call_id: Some(call_id),
            ..
        } => Some(PairKey::Function(call_id)),
        ResponseItem::CustomToolCallOutput { call_id, .. } => Some(PairKey::Custom(call_id)),
        ResponseItem::ToolSearchOutput {
            call_id: Some(call_id),
            ..
        } => Some(PairKey::Search(call_id)),
        _ => None,
    }
}

// Index borrowed IDs by kind so each hash table stores only strings.
#[derive(Default)]
struct PairIndex<'a> {
    functions: HashSet<&'a str>,
    custom: HashSet<&'a str>,
    searches: HashSet<&'a str>,
}

impl<'a> FromIterator<PairKey<'a>> for PairIndex<'a> {
    fn from_iter<T: IntoIterator<Item = PairKey<'a>>>(keys: T) -> Self {
        let mut result = Self::default();
        for key in keys {
            match key {
                PairKey::Function(id) => result.functions.insert(id),
                PairKey::Custom(id) => result.custom.insert(id),
                PairKey::Search(id) => result.searches.insert(id),
            };
        }
        result
    }
}

impl PairIndex<'_> {
    fn contains(&self, key: PairKey<'_>) -> bool {
        match key {
            PairKey::Function(id) => self.functions.contains(id),
            PairKey::Custom(id) => self.custom.contains(id),
            PairKey::Search(id) => self.searches.contains(id),
        }
    }
}

pub(super) fn repair_tool_pairs(
    items: &mut Vec<ResponseItemEnvelope>,
    restored_through_sequence: u64,
) {
    let calls = items.iter().filter_map(|entry| call_key(&entry.item));
    let outputs = items.iter().filter_map(|entry| output_key(&entry.item));
    // Equal streams prove both repairs are no-ops; unequal streams can still be valid.
    if calls.eq(outputs) {
        return;
    }
    for (index, output) in missing_call_outputs(items, restored_through_sequence)
        .into_iter()
        .rev()
    {
        items.insert(index + 1, output);
    }
    remove_orphan_outputs(items);
}

pub(crate) fn missing_call_outputs(
    items: &[ResponseItemEnvelope],
    restored_through_sequence: u64,
) -> Vec<(usize, ResponseItemEnvelope)> {
    // Forks and recovered sessions can inherit a call before its output was written.
    let may_be_unfinished = |envelope: &ResponseItemEnvelope| {
        envelope.metadata.as_ref().is_some_and(|metadata| {
            metadata.inherited_user_message
                || metadata
                    .history_sequence
                    .is_some_and(|sequence| sequence <= restored_through_sequence)
        })
    };
    let outputs = items
        .iter()
        .filter_map(|entry| output_key(&entry.item))
        .collect::<PairIndex>();
    let mut missing = Vec::new();
    for (index, envelope) in items.iter().enumerate() {
        let Some(key) = call_key(&envelope.item) else {
            continue;
        };
        if outputs.contains(key) {
            continue;
        }

        let id = envelope.item.id().map(ResponseItemId::as_str);
        let output = match key {
            PairKey::Function(call_id) => {
                if matches!(envelope.item.as_ref(), ResponseItem::LocalShellCall { .. }) {
                    if !may_be_unfinished(envelope) {
                        error_or_panic(format!(
                            "Local shell call output is missing for call id: {call_id}"
                        ));
                    }
                } else {
                    info!("Function call output is missing for call id: {call_id}");
                }
                ResponseItem::FunctionCallOutput {
                    id: synthetic_output_id("fco", id),
                    call_id: Some(call_id.to_owned()),
                    name: None,
                    namespace: None,
                    output: FunctionCallOutputPayload::from_text("aborted".to_string()),
                    internal_chat_message_metadata_passthrough: None,
                }
            }
            PairKey::Custom(call_id) => {
                if !may_be_unfinished(envelope) {
                    error_or_panic(format!(
                        "Custom tool call output is missing for call id: {call_id}"
                    ));
                }
                ResponseItem::CustomToolCallOutput {
                    id: synthetic_output_id("ctco", id),
                    call_id: call_id.to_owned(),
                    name: None,
                    output: FunctionCallOutputPayload::from_text("aborted".to_string()),
                    internal_chat_message_metadata_passthrough: None,
                }
            }
            PairKey::Search(call_id) => {
                info!("Tool search output is missing for call id: {call_id}");
                ResponseItem::ToolSearchOutput {
                    id: synthetic_output_id("tso", id),
                    call_id: Some(call_id.to_owned()),
                    status: "completed".to_string(),
                    execution: "client".to_string(),
                    tools: Vec::new(),
                    internal_chat_message_metadata_passthrough: None,
                }
            }
        };
        missing.push((index, ResponseItemEnvelope::new(output)));
    }

    missing
}

/// Derives a stable ID for a prompt-only output from its source call's item ID.
///
/// Prompt normalization can run repeatedly without persisting its synthetic
/// outputs, so the namespace and name format must remain stable across retries
/// and resumes to preserve prompt-cache reuse. Returning `None` when the source
/// call has no ID preserves the legacy behavior for older history items.
fn synthetic_output_id(prefix: &str, item_id: Option<&str>) -> Option<ResponseItemId> {
    let source_id = item_id.filter(|id| !id.is_empty())?;
    let name = format!("{prefix}:{source_id}");
    Some(ResponseItemId::with_suffix(
        prefix,
        Uuid::new_v5(&SYNTHETIC_OUTPUT_ID_NAMESPACE, name.as_bytes()),
    ))
}

pub(super) fn orphan_outputs(
    items: &[ResponseItemEnvelope],
) -> impl Iterator<Item = (usize, PairKey<'_>)> {
    let calls = items
        .iter()
        .filter_map(|entry| call_key(&entry.item))
        .collect::<PairIndex>();
    items.iter().enumerate().filter_map(move |(position, envelope)| {
        let key = output_key(&envelope.item)?;
        if calls.contains(key)
            || matches!(envelope.item.as_ref(), ResponseItem::ToolSearchOutput { execution, .. } if execution == "server")
        {
            return None;
        }
        Some((position, key))
    })
}

fn remove_orphan_outputs(items: &mut Vec<ResponseItemEnvelope>) {
    let mut orphan_positions = Vec::new();
    for (position, key) in orphan_outputs(items) {
        let (kind, call_id) = match key {
            PairKey::Function(id) => ("function call", id),
            PairKey::Custom(id) => ("custom tool call", id),
            PairKey::Search(id) => ("tool search", id),
        };
        error_or_panic(format!("Orphan {kind} output for call id: {call_id}"));
        orphan_positions.push(position);
    }

    if !orphan_positions.is_empty() {
        let mut orphan_positions = orphan_positions.into_iter().peekable();
        let mut position = 0;
        items.retain(|_| {
            let retain = orphan_positions.peek() != Some(&position);
            if !retain {
                orphan_positions.next();
            }
            position += 1;
            retain
        });
    }
}

pub(crate) fn remove_corresponding_for(items: &mut Vec<ResponseItemEnvelope>, item: &ResponseItem) {
    if let Some(key) = call_key(item) {
        remove_first_matching(items, |candidate| output_key(candidate) == Some(key));
    } else if let Some(key) = output_key(item) {
        // If both share an ID, a function output belongs to the function call first.
        if let PairKey::Function(id) = key
            && let Some(position) = items.iter().position(|entry| {
                matches!(entry.item.as_ref(), ResponseItem::FunctionCall { call_id, .. } if call_id == id)
            })
        {
            items.remove(position);
            return;
        }
        remove_first_matching(items, |candidate| call_key(candidate) == Some(key));
    }
}

fn remove_first_matching<F>(items: &mut Vec<ResponseItemEnvelope>, predicate: F)
where
    F: Fn(&ResponseItem) -> bool,
{
    if let Some(pos) = items.iter().position(|envelope| predicate(&envelope.item)) {
        items.remove(pos);
    }
}

/// Drop retired mode text from the request copy without changing the saved transcript.
pub(crate) fn strip_legacy_multi_agent_mode(items: &mut Vec<ResponseItemEnvelope>) {
    items.retain_mut(|envelope| {
        let ResponseItem::Message {
            role,
            content,
            internal_chat_message_metadata_passthrough,
            ..
        } = envelope.item.as_ref()
        else {
            return true;
        };
        let kinds = internal_chat_message_metadata_passthrough
            .as_ref()
            .and_then(|metadata| metadata.content_item_kinds.as_deref())
            .unwrap_or_default();
        if role != "developer"
            || !content
                .iter()
                .enumerate()
                .any(|(index, part)| is_legacy_multi_agent_mode(kinds.get(index), part))
        {
            return true;
        }
        let item = Arc::make_mut(&mut envelope.item);
        let Some(mut parts) = to_annotated_content(item) else {
            return true;
        };
        parts.retain(|part| !is_legacy_multi_agent_mode(Some(part.kind()), part.content()));
        item.set_id(None);
        !parts.is_empty() && set_annotated_content(item, parts).is_some()
    });
}

/// Replace unsupported media in place, keeping message annotations aligned with their content.
pub(crate) fn strip_unsupported_media(
    input_modalities: &[InputModality],
    items: &mut [ResponseItemEnvelope],
) {
    let supports_images = input_modalities.contains(&InputModality::Image);
    let supports_audio = input_modalities.contains(&InputModality::Audio);
    if supports_images && supports_audio {
        return;
    }

    let message_replacement = |part: &ContentItem| match part {
        ContentItem::InputImage { .. } if !supports_images => Some(UnsupportedMedia::IMAGE),
        ContentItem::InputAudio { .. } if !supports_audio => Some(UnsupportedMedia::AUDIO),
        _ => None,
    };
    let output_replacement = |part: &FunctionCallOutputContentItem| match part {
        FunctionCallOutputContentItem::InputImage { .. } if !supports_images => {
            Some(UnsupportedMedia::IMAGE)
        }
        FunctionCallOutputContentItem::InputAudio { .. } if !supports_audio => {
            Some(UnsupportedMedia::AUDIO)
        }
        _ => None,
    };
    for envelope in items {
        let changes = match envelope.item.as_ref() {
            ResponseItem::Message { content, .. } => {
                if !content
                    .iter()
                    .any(|part| message_replacement(part).is_some())
                {
                    normalize_message_annotations(&mut envelope.item);
                    continue;
                }
                true
            }
            ResponseItem::FunctionCallOutput { output, .. }
            | ResponseItem::CustomToolCallOutput { output, .. } => {
                output.content_items().is_some_and(|content| {
                    content
                        .iter()
                        .any(|part| output_replacement(part).is_some())
                })
            }
            ResponseItem::ImageGenerationCall { result, .. } => {
                !supports_images && !result.is_empty()
            }
            _ => false,
        };
        if !changes {
            continue;
        }
        let item = Arc::make_mut(&mut envelope.item);
        match item {
            ResponseItem::Message { .. } => {
                let Some(mut content) = to_annotated_content(item) else {
                    continue;
                };
                for part in &mut content {
                    if let Some(replacement) = message_replacement(part.content()) {
                        *part = replacement.render_fragment().into_parts().1;
                    }
                }
                let _ = set_annotated_content(item, content);
            }
            ResponseItem::FunctionCallOutput { output, .. }
            | ResponseItem::CustomToolCallOutput { output, .. } => {
                if let Some(content) = output.content_items_mut() {
                    for part in content {
                        if let Some(replacement) = output_replacement(part) {
                            *part = replacement.render().into();
                        }
                    }
                }
            }
            ResponseItem::ImageGenerationCall { result, .. } => *result = Arc::default(),
            _ => {}
        }
    }
}
