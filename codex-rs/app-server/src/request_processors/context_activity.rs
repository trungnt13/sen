//! Project confirmed operations to subscribed UIs. Do not retain note bodies,
//! create model items or insert receipts into the canonical tool history.
use codex_app_server_protocol::ThreadItemPayload;
use codex_protocol::items::ContextTransitionActor;
use codex_protocol::items::ContextTransitionKind;
use codex_protocol::items::MemoActivity;
use codex_protocol::items::TurnItem;
use codex_protocol::models::ResponseItem;
use codex_protocol::protocol::EventMsg;

pub(super) fn observe(event: &EventMsg) -> Option<ThreadItemPayload> {
    match event {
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
            Some(ThreadItemPayload::context_activity(
                format!("sen:context:{}", item.id),
                label,
            ))
        }
        EventMsg::RawResponseItem(raw) => {
            let ResponseItem::FunctionCallOutput {
                call_id: Some(id), ..
            } = &raw.item
            else {
                return None;
            };
            let label = match raw.memo_activity? {
                MemoActivity::CheckpointSaved => "✓ Checkpoint saved",
                MemoActivity::NoteUpdated | MemoActivity::CheckpointAppended => "✓ Notes updated",
                MemoActivity::CheckpointRead => ThreadItemPayload::CHECKPOINT_READ,
                MemoActivity::NoteRead | MemoActivity::Requested => return None,
            };
            Some(ThreadItemPayload::context_activity(
                format!("sen:context:{id}"),
                label,
            ))
        }
        _ => None,
    }
}
