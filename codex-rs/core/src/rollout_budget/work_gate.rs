//! Admission for new rollout work and checkpoints within a turn.

use super::ThreadBudgetPolicy;
use codex_protocol::ThreadId;
use codex_protocol::error::CodexErr;
use codex_protocol::error::Result;
use codex_protocol::protocol::SessionSource;
use std::sync::OnceLock;

#[derive(Debug, Default)]
pub struct RolloutWorkGate(OnceLock<()>);

impl RolloutWorkGate {
    pub(super) fn stop_budget(&self) {
        let _ = self.0.set(());
    }

    pub(super) fn is_stopped(&self) -> bool {
        self.0.get().is_some()
    }

    pub(super) fn check_start(&self) -> Result<()> {
        if self.is_stopped() {
            return Err(CodexErr::SessionBudgetExceeded);
        }
        Ok(())
    }

    pub(super) fn can_receive_turn_input(&self, _thread: ThreadId, _turn: &str) -> bool {
        !self.is_stopped()
    }
}

pub(super) fn defer_compaction_start(
    _policy: &ThreadBudgetPolicy,
    _source: &SessionSource,
    _phase: codex_analytics::CompactionPhase,
) -> bool {
    false
}
