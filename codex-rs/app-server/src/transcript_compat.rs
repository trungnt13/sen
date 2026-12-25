use codex_app_server_protocol::AgentMessageDelivery;
use codex_app_server_protocol::ClientResponsePayload;
use codex_app_server_protocol::ServerNotification;
use codex_app_server_protocol::Thread;
use codex_app_server_protocol::ThreadItem;
use codex_app_server_protocol::ThreadItemPayload;
use codex_app_server_protocol::ThreadItemRows;
use codex_app_server_protocol::ThreadListItem;
use codex_app_server_protocol::ThreadListRows;
use codex_app_server_protocol::ThreadTimelineEntry;
use codex_app_server_protocol::Turn;
use codex_protocol::items::ContextCompactionItem;
use codex_protocol::models::MessagePhase;

use crate::transport::OutgoingMessage;

/// Select display rows only. Desktop does not opt in to transcript APIs.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Presentation {
    Standard,
    Desktop,
    AsmV1 { note_history: bool },
}

pub(crate) fn supported(item: &ThreadItem, presentation: Presentation) -> bool {
    match presentation {
        Presentation::AsmV1 { note_history } => {
            // Only note operations carry a read-only hint.
            note_history || !matches!(item.payload.as_context_activity(), Some((_, _, Some(_))))
        }
        Presentation::Desktop => {
            !matches!(item.payload, ThreadItemPayload::InterAgentMessage { .. })
        }
        Presentation::Standard => {
            !matches!(item.payload, ThreadItemPayload::InterAgentMessage { .. })
                && item.payload.as_context_activity().is_none()
        }
    }
}

/// Quote text as Markdown inline code, including text that contains backticks.
fn inline_code(text: &str) -> String {
    let longest = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(longest + 1);
    // Markdown removes one space from each side, so padding keeps edge backticks and spaces.
    let pad = if text.starts_with(['`', ' ']) || text.ends_with(['`', ' ']) {
        " "
    } else {
        ""
    };
    format!("{fence}{pad}{text}{pad}{fence}")
}

pub(crate) fn supported_timeline(entry: &ThreadTimelineEntry, presentation: Presentation) -> bool {
    match entry {
        ThreadTimelineEntry::Item { item, .. } => supported(item, presentation),
        ThreadTimelineEntry::Realtime { .. }
        | ThreadTimelineEntry::TurnStarted { .. }
        | ThreadTimelineEntry::TurnCompleted { .. } => true,
    }
}

// Filter only the fork's display projection, never canonical/model-visible history.
// Paging cursors continue to describe the consumed storage rows, including hidden rows.
// An empty page with a next cursor is not the end of history.
pub(crate) fn filter(message: &mut OutgoingMessage, presentation: Presentation) -> bool {
    // Clients without note history still get live note rows, as before.
    let presentation = match (&*message, presentation) {
        (OutgoingMessage::AppServerNotification(event), Presentation::AsmV1 { .. })
            if matches!(event.notification, ServerNotification::ItemCompleted(_)) =>
        {
            Presentation::AsmV1 { note_history: true }
        }
        _ => presentation,
    };
    let project = |item: &mut ThreadItem| {
        if !supported(item, presentation) {
            return false;
        }
        if presentation != Presentation::Standard
            && let ThreadItemPayload::ContextCompaction { id } = &mut item.payload
            && id.starts_with(ContextCompactionItem::RESET_PREFIX)
        {
            // A start or in-flight snapshot is not proof of installation. Legacy
            // completed boundaries can lack both timestamps.
            if item.started_at_ms.is_some() && item.completed_at_ms.is_none() {
                return false;
            }
            item.payload = ThreadItemPayload::context_activity(
                std::mem::take(id),
                "↻ New context started · Memento".to_string(),
                /*read_only_hint*/ None,
            );
        }
        // Desktop folds tool rows into collapsed activity but keeps async messages in the chat.
        // Leave summaries alone: Desktop already shows their native row.
        if presentation == Presentation::Desktop
            && let Some((source, label, read_only_hint)) = item.payload.as_context_activity()
            && (read_only_hint.is_some() || source.starts_with("reset:"))
        {
            let text = match label.split_once(" · ") {
                // Message text is Markdown; keep a title like plan.md from becoming a web link.
                Some((status, title)) if read_only_hint.is_some() => {
                    format!("{status} · {}", inline_code(title))
                }
                _ => label.to_string(),
            };
            item.payload = ThreadItemPayload::AgentMessage {
                moderation: None,
                id: item.id().to_string(),
                text,
                phase: Some(MessagePhase::FinalAnswer),
                memory_citation: None,
                delivery: Some(AgentMessageDelivery::Async),
                questions: None,
                file_environment: None,
                intelligent_ui: None,
            };
        }
        true
    };
    let filter_turn = |turn: &mut Turn| turn.items.retain_mut(project);
    let filter_thread = |thread: &mut Thread| thread.turns.iter_mut().for_each(filter_turn);
    let filter_list = |entry: &mut ThreadListItem| match entry {
        ThreadListItem::Item(item) => project(item),
        ThreadListItem::Deferred { .. } => true,
    };
    let filter_item_rows = |rows: &mut ThreadItemRows| match rows {
        ThreadListRows::Original(entries) => entries.retain_mut(|entry| project(&mut entry.item)),
        ThreadListRows::Projected(entries) => {
            entries.retain_mut(|entry| filter_list(&mut entry.entry.item))
        }
    };
    match message {
        OutgoingMessage::Response(response) => match response.result.as_mut() {
            ClientResponsePayload::ThreadStart(r) => filter_thread(&mut r.thread),
            ClientResponsePayload::ThreadResume(r) => {
                filter_thread(&mut r.thread);
                if let Some(page) = &mut r.initial_turns_page {
                    page.data.iter_mut().for_each(filter_turn);
                }
            }
            ClientResponsePayload::ThreadFork(r) => filter_thread(&mut r.thread),
            ClientResponsePayload::ThreadRead(r) => filter_thread(&mut r.thread),
            ClientResponsePayload::ThreadRevert(r) => filter_thread(&mut r.thread),
            ClientResponsePayload::ThreadUnarchive(r) => filter_thread(&mut r.thread),
            ClientResponsePayload::ThreadMetadataUpdate(r) => filter_thread(&mut r.thread),
            ClientResponsePayload::ThreadList(r) => r.data.iter_mut().for_each(filter_thread),
            ClientResponsePayload::ThreadSearch(r) => {
                r.data
                    .iter_mut()
                    .for_each(|entry| filter_thread(&mut entry.thread));
            }
            ClientResponsePayload::ThreadTurnsList(r) => match &mut r.data {
                ThreadListRows::Original(entries) => {
                    entries
                        .iter_mut()
                        .for_each(|entry| filter_turn(&mut entry.turn));
                }
                ThreadListRows::Projected(entries) => {
                    for entry in entries {
                        entry.turn.items.retain_mut(filter_list);
                    }
                }
            },
            ClientResponsePayload::ThreadItemsList(r) => filter_item_rows(&mut r.data),
            ClientResponsePayload::ThreadItemsRead(r) => filter_item_rows(&mut r.data),
            ClientResponsePayload::ThreadTimelineList(r) => {
                r.data.retain_mut(|entry| match entry {
                    ThreadTimelineEntry::Item { item, .. } => project(item),
                    _ => true,
                })
            }
            ClientResponsePayload::TurnStart(r) => filter_turn(&mut r.turn),
            ClientResponsePayload::ThreadQueueStart(r) => filter_turn(&mut r.turn),
            ClientResponsePayload::ReviewStart(r) => filter_turn(&mut r.turn),
            _ => {}
        },
        OutgoingMessage::AppServerNotification(envelope) => match &mut envelope.notification {
            ServerNotification::ThreadStarted(n) => filter_thread(&mut n.thread),
            ServerNotification::TurnStarted(n) => filter_turn(&mut n.turn),
            ServerNotification::TurnCompleted(n) => filter_turn(&mut n.turn),
            ServerNotification::ItemStarted(n) => return project(&mut n.item),
            ServerNotification::ItemCompleted(n) => return project(&mut n.item),
            _ => {}
        },
        _ => {}
    }
    true
}
