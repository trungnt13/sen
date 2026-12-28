//! Project confirmed operations to subscribed UIs. Do not retain note bodies,
//! create model items or insert receipts into the canonical tool history.
use codex_app_server_protocol::ThreadItemPayload;
use codex_protocol::items::ContextTransitionActor;
use codex_protocol::items::ContextTransitionKind;
use codex_protocol::items::TurnItem;
use codex_protocol::protocol::EventMsg;

pub(super) fn observe(event: &EventMsg) -> Option<ThreadItemPayload> {
    let (id, label) = match event {
        EventMsg::ItemCompleted(event) => {
            let TurnItem::ContextCompaction(item) = &event.item else {
                return None;
            };
            let transition = item.installed?;
            let label = match transition.kind {
                // Resets replace their own boundary in the UI projection.
                ContextTransitionKind::Reset => return None,
                ContextTransitionKind::Summary => match transition.actor {
                    ContextTransitionActor::Manual => "↻ Context summarized · Manual",
                    ContextTransitionActor::Auto => "↻ Context summarized · Automatic",
                    ContextTransitionActor::Agent => "↻ Context summarized · Agent",
                    ContextTransitionActor::Unknown => "↻ Context summarized",
                },
                ContextTransitionKind::Audio | ContextTransitionKind::Unknown => return None,
            };
            (&item.id, label)
        }
        EventMsg::RawResponseItem(raw) => {
            return ThreadItemPayload::memo_activity(&raw.item, raw.memo, &raw.memo_receipts);
        }
        _ => return None,
    };
    Some(ThreadItemPayload::context_activity(
        format!("sen:context:{id}"),
        label.to_string(),
        /*read_only_hint*/ None,
    ))
}
