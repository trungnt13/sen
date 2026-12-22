//! Project confirmed operations to subscribed UIs. Do not retain note bodies,
//! create model items or insert receipts into the canonical tool history.
use codex_app_server_protocol::ThreadItemPayload;
use codex_protocol::items::ContextTransitionActor;
use codex_protocol::items::ContextTransitionKind;
use codex_protocol::items::MemoActivity;
use codex_protocol::items::TurnItem;
use codex_protocol::models::ResponseItem;
use codex_protocol::protocol::EventMsg;

pub(super) fn note_label(activity: MemoActivity) -> &'static str {
    match activity {
        MemoActivity::CheckpointSaved => "✓ Checkpoint saved",
        MemoActivity::NoteUpdated | MemoActivity::CheckpointAppended => "✓ Notes updated",
        MemoActivity::CheckpointRead => "✓ Checkpoint read",
        MemoActivity::NoteRead => "Note read",
        MemoActivity::Requested => "Request",
    }
}

pub(super) fn observe(event: &EventMsg) -> Option<ThreadItemPayload> {
    let (id, label, read_only) = match event {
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
            (&item.id, label, None)
        }
        EventMsg::RawResponseItem(raw) => {
            let ResponseItem::FunctionCallOutput {
                call_id: Some(id), ..
            } = &raw.item
            else {
                return None;
            };
            let activity = raw.memo_activity?;
            if matches!(activity, MemoActivity::NoteRead | MemoActivity::Requested) {
                return None;
            }
            (
                id,
                note_label(activity),
                Some(activity == MemoActivity::CheckpointRead),
            )
        }
        _ => return None,
    };
    Some(ThreadItemPayload::context_activity(
        format!("sen:context:{id}"),
        label,
        read_only,
    ))
}
