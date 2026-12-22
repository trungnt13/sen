//! Project confirmed operations to subscribed UIs. Do not retain note bodies,
//! create model items or insert receipts into the canonical tool history.
use codex_app_server_protocol::ThreadItemPayload;
use codex_protocol::items::ContextTransitionActor;
use codex_protocol::items::ContextTransitionKind;
use codex_protocol::items::TurnItem;
use codex_protocol::models::ResponseItem;
use codex_protocol::protocol::EventMsg;
use std::collections::HashMap;

#[derive(Default)]
pub(super) struct Activity {
    pending: HashMap<String, NoteOperation>,
}

enum NoteOperation {
    Write,
    Append,
    Read,
}

pub(super) fn note_file<'a>(path: &'a str, agent: &str) -> Option<&'a str> {
    path.strip_prefix(agent)?.strip_prefix("/notes/")
}

pub(super) fn checkpoint(file: &str) -> bool {
    matches!(file, "checkpoint" | "checkpoint.md")
}

impl Activity {
    pub(super) fn observe(&mut self, event: &EventMsg, agent: &str) -> Option<ThreadItemPayload> {
        match event {
            EventMsg::ItemCompleted(event) => {
                let TurnItem::ContextCompaction(item) = &event.item else {
                    return None;
                };
                self.pending.clear();
                let transition = item.installed?;
                let label = match transition.kind {
                    ContextTransitionKind::Reset => "↻ New context started · Memento",
                    ContextTransitionKind::Summary => match transition.actor {
                        ContextTransitionActor::Manual => "↻ Context summarized · Manual",
                        ContextTransitionActor::Auto => "↻ Context summarized · Automatic",
                        ContextTransitionActor::Agent => "↻ Context summarized · Agent",
                        ContextTransitionActor::Unknown => "↻ Context summarized",
                    },
                    ContextTransitionKind::Audio | ContextTransitionKind::Unknown => return None,
                };
                Some(ThreadItemPayload::context_activity(&item.id, label))
            }
            EventMsg::RawResponseItem(raw) => match &raw.item {
                ResponseItem::FunctionCall {
                    namespace: Some(ns),
                    name,
                    call_id,
                    ..
                } if ns == "memo" => {
                    let op = match name.as_str() {
                        "write_file" => NoteOperation::Write,
                        "append_to_file" => NoteOperation::Append,
                        "read_file" => NoteOperation::Read,
                        _ => return None,
                    };
                    self.pending.insert(call_id.clone(), op);
                    None
                }
                ResponseItem::FunctionCallOutput {
                    call_id: Some(id),
                    output,
                    ..
                } => {
                    let op = self.pending.remove(id)?;
                    if output.success != Some(true) {
                        return None;
                    }
                    #[derive(serde::Deserialize)]
                    struct Receipt<'a> {
                        #[serde(borrow)]
                        path: std::borrow::Cow<'a, str>,
                        text: Option<serde::de::IgnoredAny>,
                    }
                    let receipt: Receipt = serde_json::from_str(output.text_content()?).ok()?;
                    let file = note_file(&receipt.path, agent)?;
                    let label = match op {
                        NoteOperation::Write if checkpoint(file) => "✓ Checkpoint saved",
                        NoteOperation::Write | NoteOperation::Append => "✓ Notes updated",
                        NoteOperation::Read if checkpoint(file) && receipt.text.is_some() => {
                            ThreadItemPayload::CHECKPOINT_READ
                        }
                        NoteOperation::Read => return None,
                    };
                    Some(ThreadItemPayload::context_activity(id, label))
                }
                _ => None,
            },
            EventMsg::TurnComplete(_) | EventMsg::TurnAborted(_) => {
                self.pending.clear();
                None
            }
            _ => None,
        }
    }
}
