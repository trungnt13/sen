//! Request waiters and accounting shared by one execution.

use std::collections::HashMap;
use std::sync::Arc;

use codex_protocol::dynamic_tools::DynamicToolCallResult;
use codex_rmcp_client::ElicitationResponse;
use rmcp::model::RequestId;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use super::TurnTokenUsage;
use crate::session::step_context::StepContext;
use codex_protocol::protocol::TokenUsage;

/// Mutable state for a single turn.
#[derive(Default)]
pub(crate) struct TurnState {
    pending_elicitations: HashMap<(String, RequestId), oneshot::Sender<ElicitationResponse>>,
    pending_dynamic_tools: HashMap<String, PendingDynamicTool>,
    pub(crate) tool_calls: u64,
    pub(crate) has_memory_citation: bool,
    pub(crate) token_usage_at_turn_start: TokenUsage,
    pub(crate) token_usage_by_model: TurnTokenUsage,
    /// The last step captured for execution or selected from a speculative fallback.
    /// Remains absent until a step is captured; standalone local compaction has no step.
    pub(crate) last_known_step_context: Option<Arc<StepContext>>,
}

struct PendingDynamicTool {
    turn_id: String,
    tx: oneshot::Sender<DynamicToolCallResult>,
    cancellation: CancellationToken,
}

impl TurnState {
    pub(crate) fn clear_pending_waiters(&mut self) {
        self.pending_elicitations.clear();
        self.pending_dynamic_tools.clear();
    }

    pub(crate) fn insert_pending_elicitation(
        &mut self,
        server_name: String,
        request_id: RequestId,
        tx: oneshot::Sender<ElicitationResponse>,
    ) -> Option<oneshot::Sender<ElicitationResponse>> {
        self.pending_elicitations
            .insert((server_name, request_id), tx)
    }

    pub(crate) fn remove_pending_elicitation(
        &mut self,
        server_name: &str,
        request_id: &RequestId,
    ) -> Option<oneshot::Sender<ElicitationResponse>> {
        self.pending_elicitations
            .remove(&(server_name.to_string(), request_id.clone()))
    }

    pub(crate) fn insert_pending_dynamic_tool(
        &mut self,
        key: String,
        turn_id: String,
        tx: oneshot::Sender<DynamicToolCallResult>,
        cancellation: CancellationToken,
    ) -> Option<oneshot::Sender<DynamicToolCallResult>> {
        self.pending_dynamic_tools
            .insert(
                key,
                PendingDynamicTool {
                    turn_id,
                    tx,
                    cancellation,
                },
            )
            .map(|entry| entry.tx)
    }

    pub(crate) fn dynamic_tool_cancellation(
        &self,
        call_id: &str,
        turn_id: &str,
    ) -> Option<CancellationToken> {
        let pending = self.pending_dynamic_tools.get(call_id)?;
        (pending.turn_id == turn_id).then(|| pending.cancellation.child_token())
    }

    pub(crate) fn remove_pending_dynamic_tool(
        &mut self,
        key: &str,
    ) -> Option<oneshot::Sender<DynamicToolCallResult>> {
        self.pending_dynamic_tools.remove(key).map(|entry| entry.tx)
    }
}
