//! Count confirmed context transitions, using the producing thread's saved
//! totals as the baseline for a bounded resume.
use crate::ContextTransitionKind;
use crate::RolloutItem;
use codex_protocol::ThreadId;
use codex_protocol::protocol::EventMsg;
use schemars::JsonSchema;
use serde::Deserialize;
use serde::Serialize;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ContextCounts {
    pub resets: u64,
    pub summaries: u64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub legacy: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub incomplete: bool,
}

impl ContextCounts {
    pub fn has_activity(&self) -> bool {
        self.resets != 0 || self.summaries != 0
    }

    pub fn transition(&mut self, kind: ContextTransitionKind) {
        match kind {
            ContextTransitionKind::Reset => self.resets += 1,
            ContextTransitionKind::Summary => self.summaries += 1,
            ContextTransitionKind::Unknown => self.legacy = true,
            ContextTransitionKind::Audio => {}
        }
    }

    pub fn restore(&mut self, owner: ThreadId, item: &RolloutItem) {
        match item {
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
