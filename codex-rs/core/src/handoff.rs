use crate::context::ContextualUserFragment;
use crate::context::DeveloperInstructions;
use crate::context::RealtimeDelegation;
use crate::context_manager::ContextManager;
use codex_context_fragments::SIDE_BOUNDARY_TITLE;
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
    project_history(history, history_mode, Selection::Handoff(max_history_bytes))
}

pub(crate) fn project_native_side(
    history: &InitialHistory,
    history_mode: ThreadHistoryMode,
) -> Result<Vec<ResponseItemEnvelope>, CodexErr> {
    project_history(history, history_mode, Selection::NativeSide)
}

/// Rebuilds a Side for another provider or runtime. Its own messages take priority over the
/// parent reference, and the boundary keeps the two apart. `images` is whether the
/// destination accepts them.
pub(crate) fn project_side_switch(
    history: &[ResponseItemEnvelope],
    history_mode: ThreadHistoryMode,
    max_history_bytes: usize,
    native: bool,
    images: bool,
) -> Result<Vec<ResponseItemEnvelope>, CodexErr> {
    let boundary = history
        .iter()
        .enumerate()
        .rev()
        .find_map(|(index, item)| side_boundary_text(&item.item).map(|text| (index, text)));
    // Older Sides could lose their boundary in compaction. Treat all of their messages as
    // reference, because parent requests must not become active.
    let (parent, own, text) = match boundary {
        Some((index, text)) => (&history[..index], &history[index + 1..], Some(text)),
        None => (history, &history[..0], None),
    };
    let project = |items: &[ResponseItemEnvelope], limit| {
        let items = items.iter().cloned().map(RolloutItem::ResponseItem);
        project_side(
            &InitialHistory::Forked(items.collect()),
            history_mode,
            limit,
            images,
        )
    };
    let own = project(own, max_history_bytes)?;
    let mut remaining = max_history_bytes;
    for envelope in &own {
        remaining = remaining.saturating_sub(serialized_json_bytes(envelope.item.as_ref())?);
    }
    if native {
        remaining = remaining.min(NATIVE_SIDE_REFERENCE_MAX_KIB * 1024);
    }
    let mut boundary_text = side_conversation_boundary_text();
    // Desktop puts its own parent reference after the fixed text.
    if let Some(reference) = text.and_then(|text| text.strip_prefix(boundary_text.as_str())) {
        let cost = serialized_json_bytes(reference)?;
        if cost <= remaining {
            remaining -= cost;
            boundary_text.push_str(reference);
        }
    }
    let boundary = ResponseItemEnvelope {
        item: ResponseItem::Message {
            id: None,
            status: None,
            role: "user".to_owned(),
            phase: None,
            encrypted_content: None,
            internal_chat_message_metadata_passthrough: Some(
                InternalChatMessageMetadataPassthrough {
                    content_item_metadata: Some(vec![ContentItemMetadata::harness()]),
                    ..Default::default()
                },
            ),
            content: vec![ContentItem::InputText {
                text: boundary_text,
            }]
            .into(),
        }
        .into(),
        metadata: Some(CodexHarnessMetadata {
            inherited_user_message: true,
            portable_handoff: true,
            retain_across_windows: Some(true),
            retain_in_children: Some(false),
            ..Default::default()
        }),
    };
    let mut items = project(parent, remaining)?;
    items.push(boundary);
    items.extend(own);
    Ok(items)
}

fn side_boundary_text(item: &ResponseItem) -> Option<&str> {
    match item {
        ResponseItem::Message {
            role,
            content,
            internal_chat_message_metadata_passthrough: metadata,
            ..
        } if role == "user" && !is_authored(metadata.as_ref(), /*index*/ 0) => {
            match content.as_slice() {
                [ContentItem::InputText { text }] if text.starts_with(SIDE_BOUNDARY_TITLE) => {
                    Some(text)
                }
                _ => None,
            }
        }
        _ => None,
    }
}

/// Clients can pin text that quotes the boundary, so missing provenance is not enough.
fn is_harness_message(item: &ResponseItem) -> bool {
    matches!(item, ResponseItem::Message {
        internal_chat_message_metadata_passthrough: Some(metadata),
        ..
    } if metadata.content_item_metadata.as_deref().is_some_and(|parts| {
        !parts.is_empty()
            && parts.iter().all(|part| matches!(part.provenance, ContentItemProvenance::Harness { .. }))
    }))
}

/// Compaction pins only the fixed boundary, not a parent reference that Desktop appended.
pub(crate) fn without_side_reference(envelope: &ResponseItemEnvelope) -> ResponseItemEnvelope {
    let mut envelope = envelope.clone();
    let boundary = side_conversation_boundary_text();
    let thread_pin = envelope.metadata.as_ref().is_some_and(|metadata| {
        metadata.retain_across_windows == Some(true) && metadata.retain_in_children == Some(false)
    });
    if thread_pin
        && is_harness_message(&envelope.item)
        && side_boundary_text(&envelope.item)
            .is_some_and(|text| text.len() > boundary.len() && text.starts_with(&boundary))
        && let ResponseItem::Message { content, .. } = Arc::make_mut(&mut envelope.item)
    {
        *content = vec![ContentItem::InputText { text: boundary }].into();
    }
    envelope
}

/// Keeps a Side usable on a text-only model without hiding that an image was left out.
pub(crate) fn omit_images(item: &mut ResponseItemEnvelope) {
    if let ResponseItem::Message { content, .. } = Arc::make_mut(&mut item.item)
        && content
            .iter()
            .any(|part| matches!(part, ContentItem::InputImage { .. }))
    {
        for part in Arc::make_mut(content) {
            if matches!(part, ContentItem::InputImage { .. }) {
                *part = omitted_media();
            }
        }
    }
}

fn omitted_media() -> ContentItem {
    ContentItem::InputText {
        text: "[Attachment omitted: too large or not supported by this model]".to_owned(),
    }
}

/// Like [`project`], but keeps a message whose media cannot be sent and notes the omission.
pub(crate) fn project_side(
    history: &InitialHistory,
    history_mode: ThreadHistoryMode,
    max_history_bytes: usize,
    images: bool,
) -> Result<Vec<ResponseItemEnvelope>, CodexErr> {
    project_history(
        history,
        history_mode,
        Selection::SideHandoff {
            max_history_bytes,
            images,
        },
    )
}

enum Selection {
    Handoff(usize),
    SideHandoff {
        max_history_bytes: usize,
        images: bool,
    },
    NativeSide,
}

fn project_history(
    history: &InitialHistory,
    history_mode: ThreadHistoryMode,
    selection: Selection,
) -> Result<Vec<ResponseItemEnvelope>, CodexErr> {
    // The third value is set when unsendable media becomes a note instead of an error.
    let (side, max_history_bytes, side_images) = match selection {
        Selection::Handoff(bytes) => (false, bytes, None),
        Selection::SideHandoff {
            max_history_bytes,
            images,
        } => (false, max_history_bytes, Some(images)),
        Selection::NativeSide => (true, NATIVE_SIDE_REFERENCE_MAX_KIB * 1024, None),
    };
    let omitted = omitted_media();
    let completed = if side {
        history
            .get_rollout_items()
            .iter()
            .filter_map(|item| match item.event_msg() {
                Some(EventMsg::TurnComplete(turn)) if turn.error.is_none() => {
                    Some(turn.turn_id.as_str())
                }
                _ => None,
            })
            .collect::<HashSet<_>>()
    } else {
        HashSet::new()
    };
    let reconstructed = ContextManager::reconstruct_rollout(
        history.get_rollout_items(),
        history_mode,
        |context_ids| ContextManager::new(context_ids, /*retention*/ None),
        TruncationPolicy::Bytes(0),
    );
    let mut candidates = Vec::new();
    let mut last_source_turn = None;
    let mut turn_id = crate::session::new_submission_id();
    let mut items = reconstructed.history.iter();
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
        let omit_images = side_images == Some(false);
        let mut portable = Vec::new();
        let mut payload_bytes = 0usize;
        for (index, part) in crate::event_mapping::user_input_parts(content) {
            let mut part = part;
            let payload_len = match (role.as_str(), part) {
                (
                    "assistant",
                    ContentItem::InputText { text } | ContentItem::OutputText { text, .. },
                ) if has_text(text) => text.len(),
                ("user", _) if is_authored(metadata.as_ref(), index) => match part {
                    ContentItem::InputText { text }
                        if has_text(text) && !is_legacy_realtime_wrapper(text) =>
                    {
                        text.len()
                    }
                    ContentItem::InputImage { .. } | ContentItem::InputAudio { .. } if side => {
                        continue;
                    }
                    ContentItem::InputImage { .. } if omit_images => {
                        part = &omitted;
                        0
                    }
                    ContentItem::InputImage {
                        image: ImageReference::Inline { image_url },
                        ..
                    } if image_url.split_once(',').is_some_and(|(header, data)| {
                        !data.is_empty()
                            && matches!(
                                header,
                                "data:image/png;base64"
                                    | "data:image/jpeg;base64"
                                    | "data:image/gif;base64"
                                    | "data:image/webp;base64"
                            )
                    }) =>
                    {
                        image_url.len()
                    }
                    ContentItem::InputImage { .. } | ContentItem::InputAudio { .. }
                        if side_images.is_some() =>
                    {
                        part = &omitted;
                        0
                    }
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
            let payload_len = match part {
                ContentItem::InputText { text } if payload_len == 0 => text.len(),
                _ => payload_len,
            };
            payload_bytes = payload_bytes.saturating_add(payload_len);
            // A Side can still send an oversized message without its images.
            if payload_bytes <= max_history_bytes || side_images.is_some() {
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

    let materialize = |index: usize, omit_images: bool| {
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
                ContentItem::InputImage { .. } if omit_images => omitted.clone(),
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
            let pair = [1, 0].map(|index| materialize(index, /*omit_images*/ false));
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
        let separator = usize::from(!items.is_empty());
        let (.., parts, payload_bytes) = &candidates[index];
        let image_bytes = parts.iter().fold(0usize, |bytes, part| match part {
            ContentItem::InputImage {
                image: ImageReference::Inline { image_url },
                ..
            } => bytes.saturating_add(image_url.len()),
            _ => bytes,
        });
        let without_images = (side_images.is_some() && image_bytes > 0)
            .then(|| (true, payload_bytes.saturating_sub(image_bytes)));
        for (omit_images, payload_bytes) in
            std::iter::once((false, *payload_bytes)).chain(without_images)
        {
            // Raw UTF-8 bounds the JSON size from below without copying an oversized message.
            if payload_bytes.saturating_add(separator) > remaining {
                continue;
            }
            let envelope = materialize(index, omit_images);
            let cost = serialized_json_bytes(envelope.item.as_ref())?.saturating_add(separator);
            if cost <= remaining {
                remaining -= cost;
                items.push((index, envelope));
                break;
            }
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
