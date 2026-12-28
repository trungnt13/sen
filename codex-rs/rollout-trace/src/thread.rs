use std::path::Path;
use std::path::PathBuf;

use codex_protocol::mcp::CallToolResult;
use codex_protocol::models::ResponseItem;
use codex_protocol::protocol::AgentStatus;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::SessionSource;
use serde::Serialize;

use crate::AgentThreadId;
use crate::CodeCellTraceContext;
use crate::CodexTurnId;
use crate::CompactionId;
use crate::CompactionTraceContext;
use crate::InferenceTraceContext;
use crate::McpCallTraceContext;
use crate::RolloutStatus;
use crate::ToolCallId;
use crate::ToolDispatchInvocation;
use crate::ToolDispatchTraceContext;
use crate::TraceCaptureLimits;

/// Former environment variable for diagnostic trace recording. SEN ignores it.
pub const CODEX_ROLLOUT_TRACE_ROOT_ENV: &str = "CODEX_ROLLOUT_TRACE_ROOT";

/// Metadata for the start of a thread.
#[derive(Serialize)]
pub struct ThreadStartedTraceMetadata {
    pub thread_id: String,
    pub agent_path: String,
    pub task_name: Option<String>,
    pub nickname: Option<String>,
    pub agent_role: Option<String>,
    pub session_source: SessionSource,
    pub cwd: PathBuf,
    pub rollout_path: Option<PathBuf>,
    pub model: String,
    pub provider_name: String,
    pub approval_policy: String,
    pub permissions_profile: String,
}

/// Trace-only payload for a child completion notification delivered to its parent.
#[derive(Serialize)]
pub struct AgentResultTracePayload<'a> {
    pub child_agent_path: &'a str,
    pub message: &'a str,
    pub status: &'a AgentStatus,
}

/// Thread trace handle that records nothing in SEN.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct ThreadTraceContext;

impl ThreadTraceContext {
    pub fn disabled() -> Self {
        Self
    }

    pub fn start_root(
        _metadata: ThreadStartedTraceMetadata,
        _limits: TraceCaptureLimits,
    ) -> anyhow::Result<Self> {
        Ok(Self)
    }

    pub fn start_root_in_root_for_test(
        _root: &Path,
        _metadata: ThreadStartedTraceMetadata,
    ) -> anyhow::Result<Self> {
        Ok(Self)
    }

    pub fn flush(&self) -> anyhow::Result<()> {
        Ok(())
    }

    pub fn is_enabled(&self) -> bool {
        false
    }

    pub fn start_child_thread_trace(
        &self,
        _metadata: ThreadStartedTraceMetadata,
    ) -> anyhow::Result<Self> {
        Ok(Self)
    }

    pub fn resume_child_thread_trace(&self, _thread_id: String) -> anyhow::Result<Self> {
        Ok(Self)
    }

    pub fn record_ended(&self, _status: RolloutStatus) {}

    pub fn record_protocol_event(&self, _event: &EventMsg) {}

    pub fn record_codex_turn_event(&self, _default_turn_id: &str, _event: &EventMsg) {}

    pub fn record_tool_call_event(
        &self,
        _codex_turn_id: impl Into<CodexTurnId>,
        _event: &EventMsg,
    ) {
    }

    pub fn record_mcp_tool_result(
        &self,
        _codex_turn_id: &str,
        _tool_call_id: &ToolCallId,
        _result: &Result<CallToolResult, String>,
    ) {
    }

    pub fn record_history_item_accepted(
        &self,
        _default_turn_id: &str,
        _item: &ResponseItem,
        _source_tool_call_id: Option<&ToolCallId>,
    ) {
    }

    pub fn record_stdin_target(
        &self,
        _codex_turn_id: &str,
        _tool_call_id: &str,
        _exec_tool_call_id: &str,
    ) {
    }

    pub fn record_agent_result_interaction(
        &self,
        _child_codex_turn_id: impl Into<CodexTurnId>,
        _parent_thread_id: impl Into<AgentThreadId>,
        _payload: &AgentResultTracePayload<'_>,
    ) {
    }

    pub fn record_codex_turn_started(&self, _codex_turn_id: impl Into<CodexTurnId>) {}

    pub fn start_code_cell_trace(
        &self,
        _codex_turn_id: impl Into<CodexTurnId>,
        _runtime_cell_id: impl Into<String>,
        _model_visible_call_id: impl Into<String>,
        _source_js: impl Into<String>,
    ) -> CodeCellTraceContext {
        CodeCellTraceContext
    }

    pub fn code_cell_trace_context(
        &self,
        _codex_turn_id: impl Into<CodexTurnId>,
        _runtime_cell_id: impl Into<String>,
    ) -> CodeCellTraceContext {
        CodeCellTraceContext
    }

    pub fn start_tool_dispatch_trace(
        &self,
        _invocation: impl FnOnce() -> Option<ToolDispatchInvocation>,
    ) -> ToolDispatchTraceContext {
        ToolDispatchTraceContext
    }

    pub fn inference_trace_context(
        &self,
        _codex_turn_id: impl Into<CodexTurnId>,
        _model: impl Into<String>,
        _provider_name: impl Into<String>,
    ) -> InferenceTraceContext {
        InferenceTraceContext::disabled()
    }

    pub fn compaction_trace_context(
        &self,
        _codex_turn_id: impl Into<CodexTurnId>,
        _compaction_id: impl Into<CompactionId>,
        _model: impl Into<String>,
        _provider_name: impl Into<String>,
    ) -> CompactionTraceContext {
        CompactionTraceContext::disabled()
    }

    pub fn start_mcp_call_trace(&self, _tool_call_id: &ToolCallId) -> McpCallTraceContext {
        McpCallTraceContext::disabled()
    }
}
