use std::fmt::Display;
use std::sync::Arc;

use codex_protocol::models::ResponseItem;
use serde::Serialize;

use crate::AgentThreadId;
use crate::CodexTurnId;
use crate::CompactionId;
use crate::TraceWriter;

/// Compaction trace handle that records nothing in SEN.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct CompactionTraceContext;

/// Upstream compaction request handle that records nothing in SEN.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct CompactionTraceAttempt;

/// History checkpoint for the items replaced by compaction.
#[derive(Serialize)]
pub struct CompactionCheckpointTracePayload<'a, T = ResponseItem> {
    pub input_history: &'a [T],
    pub replacement_history: &'a [T],
}

impl CompactionTraceContext {
    pub fn disabled() -> Self {
        Self
    }

    pub fn enabled(
        _writer: Arc<TraceWriter>,
        _thread_id: AgentThreadId,
        _codex_turn_id: CodexTurnId,
        _compaction_id: CompactionId,
        _model: String,
        _provider_name: String,
    ) -> Self {
        Self
    }

    pub fn is_enabled(&self) -> bool {
        false
    }

    pub fn start_attempt<T: Serialize>(
        &self,
        _request: impl FnOnce() -> T + Send + 'static,
    ) -> CompactionTraceAttempt {
        CompactionTraceAttempt
    }

    pub fn record_installed(&self, _checkpoint: &CompactionCheckpointTracePayload<'_>) {}

    pub fn record_local_install<'a>(
        &self,
        _input: impl Iterator<Item = &'a ResponseItem>,
        _replacement: impl Iterator<Item = &'a ResponseItem>,
    ) {
    }
}

impl CompactionTraceAttempt {
    pub fn record_completed(&self, _output_items: &[ResponseItem]) {}

    pub fn record_result<E: Display>(&self, _result: Result<&[ResponseItem], E>) {}

    pub fn record_failed(&self, _error: impl Display) {}
}
