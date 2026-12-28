//! Count original records only. Replacement history can repeat a tool output;
//! a bounded resume therefore starts from the producing thread's saved totals.
use crate::ContextTransitionKind;
use crate::ResponseItemEnvelope;
use crate::RolloutItem;
use codex_protocol::ThreadId;
use codex_protocol::items::MemoActivity;
use codex_protocol::items::MemoReceipt;
use codex_protocol::items::MemoRecord;
use codex_protocol::models::ResponseItem;
use codex_protocol::protocol::EventMsg;
use schemars::JsonSchema;
use serde::Deserialize;
use serde::Serialize;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ContextCounts {
    #[serde(default)]
    pub note_writes: u64,
    #[serde(default)]
    pub note_reads: u64,
    pub resets: u64,
    pub summaries: u64,
    // Older totals counted only two filenames and omitted this flag when false.
    #[serde(default = "unknown_note_total")]
    pub ambiguous: bool,
    // Totals saved before read tracking cannot establish a zero baseline.
    #[serde(default = "unknown_note_total")]
    pub reads_unknown: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub legacy: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub incomplete: bool,
}

fn unknown_note_total() -> bool {
    true
}

impl ResponseItemEnvelope {
    pub fn memo_record(&self, owner: ThreadId) -> Option<MemoRecord> {
        self.metadata
            .as_ref()?
            .memo
            .as_deref()
            .filter(|record| record.thread_id == owner)
            .copied()
    }

    pub fn memo_receipts(&self, owner: ThreadId) -> impl DoubleEndedIterator<Item = &MemoReceipt> {
        self.metadata
            .as_ref()
            .into_iter()
            .flat_map(|metadata| &metadata.memo_receipts)
            .filter(move |receipt| receipt.record.thread_id == owner)
    }

    pub fn memo_activity(&self, owner: ThreadId) -> Option<MemoActivity> {
        self.memo_record(owner).map(|record| record.activity)
    }

    pub fn is_memo_write_request(&self) -> bool {
        matches!(self.item.as_ref(), ResponseItem::FunctionCall {
            namespace: Some(ns), name, ..
        } if ns == "memo" && matches!(name.as_str(), "write_file" | "append_to_file"))
    }
}

impl ContextCounts {
    pub fn has_activity(&self) -> bool {
        self.note_writes != 0 || self.note_reads != 0 || self.resets != 0 || self.summaries != 0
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
        for receipt in item.memo_receipts(owner) {
            match receipt.record.activity {
                MemoActivity::NoteUpdated => self.note_writes += 1,
                MemoActivity::NoteRead => self.note_reads += 1,
                MemoActivity::Requested => {}
            }
        }
        match item.memo_activity(owner) {
            Some(MemoActivity::NoteUpdated) => self.note_writes += 1,
            Some(MemoActivity::NoteRead) => self.note_reads += 1,
            Some(MemoActivity::Requested) => {}
            None if item.is_memo_write_request()
                && item.metadata.as_ref().is_none_or(|m| m.memo.is_none()) =>
            {
                // Older logs have no distinction between injected and executed writes.
                self.ambiguous = true;
            }
            None => {}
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
            _ => {}
        }
    }
}
