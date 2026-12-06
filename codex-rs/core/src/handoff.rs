use crate::context::ContextualUserFragment;
use crate::context::RealtimeDelegation;
use crate::context_manager::ContextManager;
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

pub(crate) enum PortableHistory {
    Visible,
    Hidden,
}

pub(crate) fn project(
    history: &InitialHistory,
    history_mode: ThreadHistoryMode,
    max_history_bytes: usize,
) -> Result<Vec<ResponseItemEnvelope>, CodexErr> {
    let reconstructed = ContextManager::reconstruct_rollout(
        history.get_rollout_items(),
        history_mode,
        |context_ids| ContextManager::new(context_ids, /*retention*/ None),
        TruncationPolicy::Bytes(0),
    );
    let mut candidates = Vec::new();
    let mut last_source_turn = None;
    let mut turn_id = crate::session::new_submission_id();
    for envelope in &reconstructed.history {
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
        let mut portable = Vec::new();
        let mut payload_bytes = 0usize;
        for (index, part) in crate::event_mapping::user_input_parts(content) {
            let payload_len = match (role.as_str(), part) {
                (
                    "assistant",
                    ContentItem::InputText { text } | ContentItem::OutputText { text, .. },
                ) if !text.is_empty() => text.len(),
                ("user", part) if is_authored(metadata.as_ref(), index) => match part {
                    ContentItem::InputText { text }
                        if !text.is_empty() && !is_legacy_realtime_wrapper(text) =>
                    {
                        text.len()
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
        let source_turn = envelope.item.turn_id();
        if source_turn.is_some_and(|id| last_source_turn.as_deref() != Some(id))
            || (source_turn.is_none() && role == "user")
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
        let (role, phase, source, turn_id, parts, payload_bytes) = &candidates[index];
        let separator = usize::from(!items.is_empty());
        // Raw UTF-8 bounds the JSON size from below without copying an oversized message.
        if payload_bytes.saturating_add(separator) > remaining {
            continue;
        }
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
        let envelope = portable_message(role, (*phase).clone(), source, turn_id, portable);
        let cost = serialized_json_bytes(envelope.item.as_ref())?.saturating_add(separator);
        if cost <= remaining {
            remaining -= cost;
            items.push((index, envelope));
        }
    }
    items.sort_unstable_by_key(|(index, _)| *index);
    Ok(items.into_iter().map(|(_, envelope)| envelope).collect())
}

/// Native Side receives at most one complete exchange from the frozen source prefix.
pub(crate) fn project_native_side(
    history: &InitialHistory,
    history_mode: ThreadHistoryMode,
) -> Result<Vec<ResponseItemEnvelope>, CodexErr> {
    const BUDGET: usize = 2 * 1024;
    let completed = history
        .get_rollout_items()
        .iter()
        .filter_map(|item| match item.event_msg() {
            Some(EventMsg::TurnComplete(turn)) if turn.error.is_none() => {
                Some(turn.turn_id.as_str())
            }
            _ => None,
        })
        .collect::<HashSet<_>>();
    let reconstructed = ContextManager::reconstruct_rollout(
        history.get_rollout_items(),
        history_mode,
        |context_ids| ContextManager::new(context_ids, /*retention*/ None),
        TruncationPolicy::Bytes(0),
    );
    let mut messages = reconstructed.history.iter().rev().filter_map(|source| {
        let ResponseItem::Message {
            role,
            content,
            phase,
            encrypted_content: None,
            internal_chat_message_metadata_passthrough: metadata,
            ..
        } = source.item.as_ref()
        else {
            return None;
        };
        let turn = source.item.turn_id()?;
        if !completed.contains(turn)
            || source
                .metadata
                .as_ref()
                .is_some_and(|meta| !is_transferable(meta) || meta.portable_handoff)
            || (role == "assistant" && InterAgentCommunication::is_message_content(content))
        {
            return None;
        }
        let mut texts = crate::event_mapping::user_input_parts(content)
            .filter_map(move |(index, part)| match (role.as_str(), part) {
                (
                    "assistant",
                    ContentItem::OutputText { text, .. } | ContentItem::InputText { text },
                ) if matches!(phase, Some(MessagePhase::FinalAnswer) | None)
                    && !text.trim().is_empty() =>
                {
                    Some(text)
                }
                ("user", ContentItem::InputText { text })
                    if !text.trim().is_empty()
                        && is_authored(metadata.as_ref(), index)
                        && !is_legacy_realtime_wrapper(text) =>
                {
                    Some(text)
                }
                _ => None,
            })
            .peekable();
        texts.peek()?;
        Some((turn, role.as_str(), phase, source, texts))
    });
    let Some((source_turn, _, phase, answer, answer_parts)) =
        messages.find(|(_, role, _, _, _)| *role == "assistant")
    else {
        return Ok(Vec::new());
    };
    let Some((_, _, _, user, user_parts)) =
        messages.find(|(turn, role, _, _, _)| *turn == source_turn && *role == "user")
    else {
        return Ok(Vec::new());
    };

    let turn = crate::session::new_submission_id();
    let mut projected = Vec::new();
    let mut remaining = BUDGET - 2; // JSON array brackets.
    for (role, phase, source, parts) in [
        ("user", None, user, user_parts),
        ("assistant", phase.clone(), answer, answer_parts),
    ] {
        let mut content = Vec::new();
        let mut raw_bytes = 0usize;
        for text in parts {
            raw_bytes = raw_bytes.saturating_add(text.len());
            if raw_bytes > remaining {
                break;
            }
            content.push(if role == "user" {
                ContentItem::InputText { text: text.clone() }
            } else {
                ContentItem::OutputText {
                    text: text.clone(),
                    annotations: None,
                    logprobs: None,
                }
            });
        }
        if content.is_empty() || raw_bytes > remaining {
            return Ok(Vec::new());
        }
        let item = portable_message(role, phase, source, &turn, content);
        let cost = serialized_json_bytes(item.item.as_ref())? + usize::from(!projected.is_empty());
        if cost > remaining {
            return Ok(Vec::new());
        }
        remaining -= cost;
        projected.push(item);
    }
    let (_, reference) =
        crate::external_runtime::reference_message(&projected).map_err(|error| {
            CodexErr::Fatal(format!("could not encode native Side reference: {error}"))
        })?;
    if serialized_json_bytes(&reference)? > BUDGET {
        return Ok(Vec::new());
    }
    Ok(projected)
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
