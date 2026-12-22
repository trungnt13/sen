//! Count original records only. Replacement history can repeat a tool output;
//! a bounded resume therefore starts from the producing thread's saved totals.
use crate::ContextTransitionKind;
use crate::ResponseItemEnvelope;
use crate::RolloutItem;
use codex_protocol::ThreadId;
use codex_protocol::items::MemoActivity;
use codex_protocol::models::ResponseItem;
use codex_protocol::openai_models::NativeRuntime;
use codex_protocol::protocol::EventMsg;
use schemars::JsonSchema;
use serde::Deserialize;
use serde::Serialize;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ContextCounts {
    pub checkpoints: u64,
    pub resets: u64,
    pub summaries: u64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ambiguous: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub legacy: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub incomplete: bool,
}

impl ContextCounts {
    pub fn has_activity(&self) -> bool {
        self.checkpoints != 0 || self.resets != 0 || self.summaries != 0
    }

    pub fn transition(&mut self, kind: ContextTransitionKind) {
        match kind {
            ContextTransitionKind::Reset => self.resets += 1,
            ContextTransitionKind::Summary => self.summaries += 1,
            ContextTransitionKind::Unknown => self.legacy = true,
            ContextTransitionKind::Audio => {}
        }
    }

    pub fn record(&mut self, owner: ThreadId, item: &ResponseItemEnvelope) {
        if let Some(record) = item.metadata.as_ref().and_then(|m| m.memo.as_deref()) {
            if record.thread_id == owner {
                match record.activity {
                    MemoActivity::CheckpointSaved | MemoActivity::CheckpointAppended => {
                        self.checkpoints += 1;
                    }
                    MemoActivity::NoteUpdated => self.ambiguous = true,
                    MemoActivity::Requested
                    | MemoActivity::CheckpointRead
                    | MemoActivity::NoteRead => {}
                }
            }
        } else if matches!(item.item.as_ref(), ResponseItem::FunctionCall {
            namespace: Some(ns), name, ..
        } if ns == "memo" && matches!(name.as_str(), "write_file" | "append_to_file"))
        {
            // Older logs have no distinction between injected and executed writes.
            self.ambiguous = true;
        }
    }

    pub fn restore(&mut self, owner: ThreadId, item: &RolloutItem) {
        match item {
            RolloutItem::ResponseItem(record) => self.record(owner, record),
            RolloutItem::Compacted(item) => {
                match item.resume_metadata.as_ref().and_then(|m| m.context_counts) {
                    Some((id, totals)) if id == owner => *self = totals,
                    Some(_) => *self = Self::default(),
                    // A full replay may already have confirmed activity before a stock boundary.
                    None if self.has_activity() => self.legacy = true,
                    None => self.incomplete = true,
                }
            }
            RolloutItem::EventMsg {
                event: EventMsg::ThreadRolledBack(_),
                ..
            } => self.incomplete = true,
            RolloutItem::EventMsg {
                event: EventMsg::ThreadSettingsApplied(event),
                ..
            } if event.thread_id == Some(owner) => {
                self.incomplete |= NativeRuntime::for_model(&event.thread_settings.model).is_some();
            }
            _ => {}
        }
    }
}
