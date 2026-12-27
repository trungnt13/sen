use crate::context::ContextualUserFragment;
use crate::context::DeveloperInstructions;
use crate::context::RealtimeDelegation;
use crate::context_manager::ContextManager;
use codex_context_fragments::side_conversation_boundary;
use codex_context_fragments::side_conversation_boundary_text;
use codex_history::CodexHarnessMetadata;
use codex_history::HEARTBEAT_CONTENT_KIND;
use codex_history::InitialHistory;
use codex_history::ResponseItemEnvelope;
use codex_history::RolloutItem;
use codex_protocol::ThreadId;
use codex_protocol::dynamic_tools::DynamicToolNamespaceTool;
use codex_protocol::dynamic_tools::DynamicToolSpec;
use codex_protocol::error::CodexErr;
use codex_protocol::models::ContentItem;
use codex_protocol::models::ContentItemKind;
use codex_protocol::models::ContentItemMetadata;
use codex_protocol::models::ContentItemProvenance;
use codex_protocol::models::ImageReference;
use codex_protocol::models::InternalChatMessageMetadataPassthrough;
use codex_protocol::models::MessagePhase;
use codex_protocol::models::ResponseItem;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::InterAgentCommunication;
use codex_protocol::protocol::ItemCompletedEvent;
use codex_protocol::protocol::ThreadHistoryMode;
use codex_protocol::protocol::TruncationPolicy;
use codex_protocol::protocol::TurnCompleteEvent;
use codex_protocol::protocol::TurnStartedEvent;
use codex_utils_string::serialized_json_bytes;
use std::collections::HashSet;
use std::sync::Arc;

pub(crate) enum PortableHistory {
    Visible,
    Hidden,
}

/// Maximum initial native Side reference size, in KiB.
pub const NATIVE_SIDE_REFERENCE_MAX_KIB: usize = 4;

pub(crate) fn project(
    history: &InitialHistory,
    history_mode: ThreadHistoryMode,
    max_history_bytes: usize,
) -> Result<Vec<ResponseItemEnvelope>, CodexErr> {
    select(
        &reconstruct(history, history_mode),
        Selection::Handoff(max_history_bytes),
    )
}

/// A Side stays usable without media that the destination cannot receive.
pub(crate) fn project_side(
    history: &InitialHistory,
    history_mode: ThreadHistoryMode,
    max_history_bytes: usize,
) -> Result<Vec<ResponseItemEnvelope>, CodexErr> {
    select(
        &reconstruct(history, history_mode),
        Selection::SideCopy(max_history_bytes),
    )
}

pub(crate) fn project_native_side(
    history: &InitialHistory,
    history_mode: ThreadHistoryMode,
) -> Result<Vec<ResponseItemEnvelope>, CodexErr> {
    let completed = history
        .get_rollout_items()
        .iter()
        .filter_map(|item| match item.event_msg() {
            Some(EventMsg::TurnComplete(turn)) if turn.error.is_none() => {
                Some(turn.turn_id.as_str())
            }
            _ => None,
        })
        .collect();
    select(
        &reconstruct(history, history_mode),
        Selection::NativeSide(completed),
    )
}

/// Rebuilds a Side for another provider or runtime. Its own messages take priority over the
/// parent reference, and the boundary keeps the two apart. Without `images`, the destination
/// accepts only text.
pub(crate) fn project_side_switch(
    history: &[ResponseItemEnvelope],
    max_history_bytes: usize,
    native: bool,
    images: bool,
) -> Result<Vec<ResponseItemEnvelope>, CodexErr> {
    let mut history = history.to_vec();
    if !images {
        for item in &mut history {
            omit_media(item, /*keep_inline_images*/ false);
        }
    }
    let index = history
        .iter()
        .rposition(|item| side_boundary_reference(&item.item).is_some());
    // Older Sides could lose their boundary in compaction. Treat all of their messages as
    // reference, because parent requests must not become active.
    let (parent, own) = match index {
        Some(index) => (&history[..index], &history[index + 1..]),
        None => (&history[..], &[][..]),
    };
    let own = select(own, Selection::SideCopy(max_history_bytes))?;
    let mut remaining = max_history_bytes;
    for envelope in &own {
        remaining = remaining.saturating_sub(serialized_json_bytes(envelope.item.as_ref())?);
    }
    if native {
        remaining = remaining.min(NATIVE_SIDE_REFERENCE_MAX_KIB * 1024);
    }
    let mut boundary = ResponseItemEnvelope::new(side_conversation_boundary());
    let mut pin = true;
    if let ResponseItem::Message {
        content,
        internal_chat_message_metadata_passthrough: metadata,
        ..
    } = Arc::make_mut(&mut boundary.item)
    {
        // Desktop puts its own parent reference after the fixed text.
        if let Some(reference) =
            index.and_then(|index| side_boundary_reference(&history[index].item))
            && let cost = serialized_json_bytes(reference)?
            && cost <= remaining
        {
            remaining -= cost;
            let text = side_conversation_boundary_text() + reference;
            pin = text.len() <= NATIVE_SIDE_REFERENCE_MAX_KIB * 1024;
            *content = vec![ContentItem::InputText { text }].into();
        }
        metadata.get_or_insert_default().content_item_metadata =
            Some(vec![ContentItemMetadata::harness()]);
    }
    boundary.metadata = Some(CodexHarnessMetadata {
        inherited_user_message: true,
        portable_handoff: true,
        retain_across_windows: pin.then_some(true),
        retain_in_children: Some(false),
        ..Default::default()
    });
    let mut items = select(parent, Selection::SideCopy(remaining))?;
    items.push(boundary);
    items.extend(own);
    Ok(items)
}

/// Returns what follows the fixed text of a Side boundary.
fn side_boundary_reference(item: &ResponseItem) -> Option<&str> {
    let ResponseItem::Message {
        role,
        content,
        encrypted_content: None,
        internal_chat_message_metadata_passthrough: metadata,
        ..
    } = item
    else {
        return None;
    };
    match content.as_slice() {
        [ContentItem::InputText { text }]
            if role == "user" && !is_authored(metadata.as_ref(), /*index*/ 0) =>
        {
            text.strip_prefix(&side_conversation_boundary_text())
        }
        _ => None,
    }
}

const OMITTED_MEDIA: &str = "[Attachment omitted: too large or not supported by this model]";

/// Replaces media with a note, so that the text of its message is kept.
pub(crate) fn omit_media(envelope: &mut ResponseItemEnvelope, keep_inline_images: bool) {
    let omit = |part: &ContentItem| {
        matches!(
            part,
            ContentItem::InputImage { .. } | ContentItem::InputAudio { .. }
        ) && !(keep_inline_images && is_inline_image(part))
    };
    if !matches!(envelope.item.as_ref(), ResponseItem::Message { content, .. } if content.iter().any(omit))
    {
        return;
    }
    if let ResponseItem::Message { content, .. } = Arc::make_mut(&mut envelope.item) {
        for part in Arc::make_mut(content).iter_mut().filter(|part| omit(part)) {
            *part = ContentItem::InputText {
                text: OMITTED_MEDIA.to_owned(),
            };
        }
    }
}

fn is_inline_image(part: &ContentItem) -> bool {
    matches!(part, ContentItem::InputImage { image: ImageReference::Inline { image_url }, .. }
    if image_url.split_once(',').is_some_and(|(header, data)| {
        !data.is_empty()
            && matches!(
                header,
                "data:image/png;base64"
                    | "data:image/jpeg;base64"
                    | "data:image/gif;base64"
                    | "data:image/webp;base64"
            )
    }))
}

fn reconstruct(
    history: &InitialHistory,
    history_mode: ThreadHistoryMode,
) -> Vec<ResponseItemEnvelope> {
    ContextManager::reconstruct_rollout(
        history.get_rollout_items(),
        history_mode,
        |context_ids| ContextManager::new(context_ids, /*retention*/ None),
        TruncationPolicy::Bytes(0),
    )
    .history
}

enum Selection<'a> {
    Handoff(usize),
    /// Like a handoff, but notes media that is unsupported or does not fit.
    SideCopy(usize),
    /// The latest exchange among these completed turns.
    NativeSide(HashSet<&'a str>),
}

fn select(
    items: &[ResponseItemEnvelope],
    selection: Selection<'_>,
) -> Result<Vec<ResponseItemEnvelope>, CodexErr> {
    let note_media = matches!(selection, Selection::SideCopy(_));
    let (side, max_history_bytes, completed) = match selection {
        Selection::Handoff(bytes) | Selection::SideCopy(bytes) => (false, bytes, HashSet::new()),
        Selection::NativeSide(completed) => (true, NATIVE_SIDE_REFERENCE_MAX_KIB * 1024, completed),
    };
    let mut candidates = Vec::new();
    let mut last_source_turn = None;
    let mut turn_id = crate::session::new_submission_id();
    let mut items = items.iter();
    let mut source_exchange = None;
    let has_text = |text: &str| !if side { text.trim() } else { text }.is_empty();
    // Side scans backwards and stops after the user and assistant messages of one turn.
    while let Some(envelope) = if side {
        items.next_back()
    } else {
        items.next()
    } {
        let ResponseItem::Message {
            role,
            content,
            phase,
            encrypted_content: None,
            internal_chat_message_metadata_passthrough: metadata,
            ..
        } = envelope.item.as_ref()
        else {
            continue;
        };
        if envelope
            .metadata
            .as_ref()
            .is_some_and(|meta| !is_transferable(meta))
            || (role == "assistant" && InterAgentCommunication::is_message_content(content))
        {
            continue;
        }
        let source_turn = envelope.item.turn_id();
        if side
            && (!source_turn.is_some_and(|id| completed.contains(id))
                || envelope
                    .metadata
                    .as_ref()
                    .is_some_and(|meta| meta.portable_handoff)
                || match source_exchange {
                    None => {
                        role != "assistant"
                            || !matches!(phase, Some(MessagePhase::FinalAnswer) | None)
                    }
                    Some(id) => role != "user" || source_turn != Some(id),
                })
        {
            continue;
        }
        let mut portable = Vec::new();
        let mut payload_bytes = 0usize;
        for (index, part) in crate::event_mapping::user_input_parts(content) {
            let payload_len = match (role.as_str(), part) {
                (
                    "assistant",
                    ContentItem::InputText { text } | ContentItem::OutputText { text, .. },
                ) if has_text(text) => text.len(),
                ("user", part) if is_authored(metadata.as_ref(), index) => match part {
                    ContentItem::InputText { text }
                        if has_text(text) && !is_legacy_realtime_wrapper(text) =>
                    {
                        text.len()
                    }
                    ContentItem::InputImage { .. } | ContentItem::InputAudio { .. } if side => {
                        continue;
                    }
                    ContentItem::InputImage { .. } | ContentItem::InputAudio { .. }
                        if note_media =>
                    {
                        OMITTED_MEDIA.len()
                    }
                    ContentItem::InputImage {
                        image: ImageReference::Inline { image_url },
                        ..
                    } if is_inline_image(part) => image_url.len(),
                    ContentItem::InputImage { .. } | ContentItem::InputAudio { .. } => {
                        return Err(CodexErr::InvalidRequest(
                            "handoff supports only inline PNG, JPEG, GIF, and WebP media"
                                .to_owned(),
                        ));
                    }
                    ContentItem::InputText { .. } | ContentItem::OutputText { .. } => continue,
                },
                _ => continue,
            };
            payload_bytes = payload_bytes.saturating_add(payload_len);
            if payload_bytes <= max_history_bytes {
                portable.push(part);
            }
        }
        if payload_bytes == 0 {
            continue;
        }
        if !side
            && (source_turn.is_some_and(|id| last_source_turn.as_deref() != Some(id))
                || (source_turn.is_none() && role == "user"))
        {
            turn_id = crate::session::new_submission_id();
            last_source_turn = source_turn.map(str::to_owned);
        }
        candidates.push((
            role.as_str(),
            phase,
            envelope,
            turn_id.clone(),
            portable,
            payload_bytes,
        ));
        if side {
            if source_exchange.is_some() {
                break;
            }
            source_exchange = source_turn;
        }
    }

    let materialize = |index: usize| {
        let (role, phase, source, turn_id, parts, _) = &candidates[index];
        let portable = parts
            .iter()
            .map(|&part| match part {
                ContentItem::InputText { text } | ContentItem::OutputText { text, .. }
                    if *role == "assistant" =>
                {
                    ContentItem::OutputText {
                        text: text.clone(),
                        annotations: None,
                        logprobs: None,
                    }
                }
                part => part.clone(),
            })
            .collect::<Vec<_>>();
        portable_message(role, (*phase).clone(), source, turn_id, portable)
    };
    if side {
        if candidates.len() != 2 {
            return Ok(Vec::new());
        }
        if candidates[0].5.saturating_add(candidates[1].5) <= max_history_bytes {
            let pair = [materialize(1), materialize(0)];
            let payload = pair.each_ref().map(|message| message.item.as_ref());
            let (_, reference) =
                crate::external_runtime::reference_message(&pair).map_err(|error| {
                    CodexErr::Fatal(format!("could not encode native Side reference: {error}"))
                })?;
            if serialized_json_bytes(&payload)? <= max_history_bytes
                && serialized_json_bytes(&reference)? <= max_history_bytes
            {
                return Ok(Vec::from(pair));
            }
        }
        let notice: ResponseItem = ContextualUserFragment::into(DeveloperInstructions::new(
            format!(
                "The latest parent exchange exceeded the {NATIVE_SIDE_REFERENCE_MAX_KIB} KiB Side seed limit and was not included. Use the existing parent chat reader if you need it."
            ),
        ));
        return Ok(vec![notice.into()]);
    }

    let preferred = [
        candidates.iter().rposition(|(role, ..)| *role == "user"),
        candidates
            .iter()
            .rposition(|(role, ..)| *role == "assistant"),
        candidates.iter().position(|(role, ..)| *role == "user"),
    ];
    let order = preferred
        .into_iter()
        .flatten()
        .chain((0..candidates.len()).rev());
    let mut tried = vec![false; candidates.len()];
    // Reserve JSON array brackets for any nonempty selection.
    let mut remaining = max_history_bytes.saturating_sub(2);
    let mut items = Vec::new();
    for index in order {
        if std::mem::replace(&mut tried[index], true) {
            continue;
        }
        let payload_bytes = candidates[index].5;
        let separator = usize::from(!items.is_empty());
        // Raw UTF-8 bounds the JSON size from below without copying an oversized message.
        if payload_bytes.saturating_add(separator) > remaining {
            continue;
        }
        let mut envelope = materialize(index);
        if note_media {
            omit_media(&mut envelope, /*keep_inline_images*/ true);
        }
        let mut cost = serialized_json_bytes(envelope.item.as_ref())?.saturating_add(separator);
        if note_media && cost > remaining {
            omit_media(&mut envelope, /*keep_inline_images*/ false);
            cost = serialized_json_bytes(envelope.item.as_ref())?.saturating_add(separator);
        }
        if cost <= remaining {
            remaining -= cost;
            items.push((index, envelope));
        }
    }
    items.sort_unstable_by_key(|(index, _)| *index);
    Ok(items.into_iter().map(|(_, envelope)| envelope).collect())
}

/// The existing parent reader can be used without inheriting the parent's other tools.
pub(crate) fn native_side_reader(history: &InitialHistory) -> Vec<DynamicToolSpec> {
    history
        .get_dynamic_tools()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|tool| {
            let DynamicToolSpec::Namespace(mut namespace) = tool else {
                return None;
            };
            if !matches!(namespace.name.as_str(), "codex_app" | "codex_tui") {
                return None;
            }
            namespace.tools.retain(|entry| {
                let DynamicToolNamespaceTool::Function(tool) = entry;
                tool.name == "read_thread"
            });
            (!namespace.tools.is_empty()).then_some(DynamicToolSpec::Namespace(namespace))
        })
        .collect()
}

fn portable_message(
    role: &str,
    phase: Option<MessagePhase>,
    source: &ResponseItemEnvelope,
    turn_id: &str,
    portable: Vec<ContentItem>,
) -> ResponseItemEnvelope {
    ResponseItemEnvelope {
        item: ResponseItem::Message {
            id: None,
            status: None,
            role: role.to_owned(),
            phase,
            encrypted_content: None,
            internal_chat_message_metadata_passthrough: Some(
                InternalChatMessageMetadataPassthrough {
                    turn_id: Some(turn_id.to_owned()),
                    content_item_metadata: (role == "user")
                        .then(|| vec![ContentItemMetadata::user(); portable.len()]),
                    ..Default::default()
                },
            ),
            content: portable.into(),
        }
        .into(),
        metadata: Some(CodexHarnessMetadata {
            retain_in_children: source
                .metadata
                .as_ref()
                .and_then(|meta| meta.retain_in_children),
            retain_across_windows: source
                .metadata
                .as_ref()
                .and_then(|meta| meta.retain_across_windows),
            inherited_user_message: true,
            portable_handoff: true,
            ..Default::default()
        }),
    }
}

fn is_transferable(meta: &CodexHarnessMetadata) -> bool {
    !meta.compaction_output
        && meta.realtime_handoff.is_none()
        && meta.realtime_session_input.is_none()
        && !meta.realtime_session_end_input
}

pub(crate) fn copied_turns(items: Vec<RolloutItem>, thread_id: ThreadId) -> Vec<RolloutItem> {
    let turn_id = |record: &RolloutItem| match record {
        RolloutItem::ResponseItem(item) => item.item.turn_id().unwrap_or_default().to_owned(),
        _ => unreachable!("a projected prefix contains only model messages"),
    };
    let mut rollout = Vec::new();
    for turn in items.chunk_by(|a, b| turn_id(a) == turn_id(b)) {
        let turn_id = turn_id(&turn[0]);
        if turn_id.is_empty() {
            rollout.extend_from_slice(turn);
            continue;
        }
        rollout.push(RolloutItem::EventMsg(EventMsg::TurnStarted(
            TurnStartedEvent {
                client_turn_id: None,
                turn_id: turn_id.clone(),
                root_turn_id: None,
                trace_id: None,
                started_at: None,
                turn_attribution: None,
                model_context_window: None,
                collaboration_mode_kind: Default::default(),
            },
        )));
        for record in turn {
            rollout.push(record.clone());
            if let RolloutItem::ResponseItem(envelope) = record
                && let Some(item) = crate::event_mapping::parse_turn_item(&envelope.item)
            {
                rollout.extend(
                    item.as_legacy_events(/*show_raw_agent_reasoning*/ false)
                        .into_iter()
                        .map(RolloutItem::EventMsg),
                );
                rollout.push(RolloutItem::EventMsg(EventMsg::ItemCompleted(
                    ItemCompletedEvent {
                        thread_id,
                        turn_id: turn_id.clone(),
                        item,
                        content_token_count: None,
                        started_at_ms: None,
                        completed_at_ms: crate::turn_timing::now_unix_timestamp_ms(),
                    },
                )));
            }
        }
        rollout.push(RolloutItem::EventMsg(EventMsg::TurnComplete(
            TurnCompleteEvent {
                client_turn_id: None,
                turn_id,
                root_turn_id: None,
                last_agent_message: None,
                error: None,
                started_at: None,
                completed_at: None,
                duration_ms: None,
                time_to_first_token_ms: None,
            },
        )));
    }
    rollout
}

fn is_authored(metadata: Option<&InternalChatMessageMetadataPassthrough>, index: usize) -> bool {
    let kind = metadata
        .and_then(|meta| meta.content_item_kinds.as_ref()?.get(index))
        .map(|kind| kind.as_str());
    match metadata
        .and_then(|meta| meta.content_item_metadata.as_ref()?.get(index))
        .map(|entry| &entry.provenance)
    {
        Some(ContentItemProvenance::User) => kind != Some(HEARTBEAT_CONTENT_KIND),
        None | Some(ContentItemProvenance::Unknown) => {
            matches!(kind, Some("user.text" | "user.image" | "user.audio"))
        }
        _ => false,
    }
}

fn is_legacy_realtime_wrapper(text: &str) -> bool {
    // Old realtime writers recorded these rendered transcripts as ordinary user input.
    // Only the generated layout is ambiguous, not text merely enclosed in the tag.
    let (open, close) = RealtimeDelegation::type_markers();
    text.strip_prefix(open)
        .and_then(|body| body.strip_suffix(close))
        .map(|body| {
            body.strip_prefix("\n  <source>transcript_tail_flush</source>")
                .unwrap_or(body)
        })
        .and_then(|body| body.strip_prefix("\n  <input>"))
        .and_then(|body| body.split_once("</input>\n"))
        .is_some_and(|(_, tail)| {
            tail.is_empty()
                || (tail.starts_with("  <transcript_delta>")
                    && tail.ends_with("</transcript_delta>\n"))
        })
}

/// Keep whole messages, newest first for budgeting, then restore conversation order.
pub(crate) fn append_parent_user_messages(
    history: &ContextManager,
    output: &mut String,
) -> Option<&'static str> {
    const SEP: &str = "\n--- Parent user message ---\n";
    const WARNING: &str = "Parent user history may be incomplete. Some messages may be unavailable, non-text, or too large to include verbatim.";
    let mut remaining = 32 * 1024;
    let mut messages = Vec::new();
    let mut incomplete = history.history_version() != 0;
    for envelope in history.annotated_items().iter().rev() {
        let item = envelope.item.as_ref();
        let ResponseItem::Message { role, content, .. } = item else {
            continue;
        };
        let meta = envelope.metadata.as_ref();
        if role != "user" || meta.is_some_and(|m| m.inherited_user_message || !is_transferable(m)) {
            continue;
        }
        if meta.is_some_and(|m| {
            m.source_incomplete
                || m.retained_source
                    .as_ref()
                    .is_some_and(|source| !source.complete)
        }) {
            incomplete = true;
            continue;
        }
        let source = item.internal_chat_message_metadata_passthrough();
        let kinds = source.and_then(|m| m.content_item_kinds.as_ref());
        let mut parts = Vec::new();
        for (i, part) in crate::event_mapping::user_input_parts(content) {
            let kind = kinds.and_then(|k| k.get(i)).map(ContentItemKind::as_str);
            if kind == Some("user.native_selection") {
                continue;
            }
            if is_authored(source, i) {
                match part {
                    ContentItem::InputText { text } if !is_legacy_realtime_wrapper(text) => {
                        parts.push(text.as_str())
                    }
                    _ => incomplete = true,
                }
            } else if kind == Some("unknown") {
                // A compaction marker can separate two fragments of one input.
                parts.clear();
                break;
            }
        }
        if parts.is_empty() {
            incomplete |= crate::context::is_user_authorization_message(item);
            continue;
        }
        let bytes = SEP.len() + parts.iter().map(|s| s.len()).sum::<usize>();
        if bytes <= remaining {
            remaining -= bytes;
            messages.push(parts.concat());
        } else {
            incomplete = true;
        }
    }
    let warning = (incomplete || messages.is_empty()).then_some(WARNING);
    if let Some(message) = warning {
        output.push_str("\nWARNING: ");
        output.push_str(message);
    }
    for message in messages.iter().rev() {
        output.push_str(SEP);
        output.push_str(message);
    }
    warning
}
