use std::path::PathBuf;

use codex_protocol::ThreadId;
use codex_protocol::items::HookPromptFragment;
use codex_protocol::protocol::HookCompletedEvent;
use codex_protocol::protocol::TokenUsage;
use codex_utils_absolute_path::AbsolutePathBuf;
use codex_utils_path_uri::PathUri;
use serde::Serialize;
use serde_json::Map;
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubagentHookContext {
    pub agent_id: String,
    pub agent_type: String,
}

#[derive(Debug, Clone)]
pub struct PreCompactRequest {
    pub session_id: ThreadId,
    pub turn_id: String,
    pub subagent: Option<SubagentHookContext>,
    pub cwd: AbsolutePathBuf,
    pub transcript_path: Option<PathBuf>,
    pub model: String,
    pub trigger: String,
}

#[derive(Debug, Clone)]
pub struct PostCompactRequest {
    pub session_id: ThreadId,
    pub turn_id: String,
    pub subagent: Option<SubagentHookContext>,
    pub cwd: AbsolutePathBuf,
    pub transcript_path: Option<PathBuf>,
    pub model: String,
    pub trigger: String,
}

#[derive(Debug, Default)]
pub struct StatelessHookOutcome {
    pub hook_events: Vec<HookCompletedEvent>,
    pub should_stop: bool,
    pub stop_reason: Option<String>,
}

#[derive(Debug, Default)]
pub struct PreCompactOutcome {
    pub hook_events: Vec<HookCompletedEvent>,
    pub should_stop: bool,
    pub stop_reason: Option<String>,
}

#[derive(Debug, Clone)]
pub struct InterruptRequest {
    pub session_id: ThreadId,
    pub turn_id: String,
    pub cwd: AbsolutePathBuf,
    pub transcript_path: Option<PathBuf>,
    pub model: String,
    pub permission_mode: String,
    pub request_metadata: Option<Map<String, Value>>,
}

#[derive(Debug, Default)]
pub struct InterruptOutcome {
    pub hook_events: Vec<HookCompletedEvent>,
}

#[derive(Debug, Clone)]
pub struct PermissionRequestRequest {
    pub session_id: ThreadId,
    pub turn_id: String,
    pub subagent: Option<SubagentHookContext>,
    pub cwd: PathBuf,
    pub tool_cwd: Option<PathUri>,
    pub transcript_path: Option<PathBuf>,
    pub model: String,
    pub permission_mode: String,
    pub tool_name: String,
    pub matcher_aliases: Vec<String>,
    pub run_id_suffix: String,
    pub tool_input: Value,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PermissionRequestDecision {
    Allow,
    Deny { message: String },
}

#[derive(Debug, Default)]
pub struct PermissionRequestOutcome {
    pub hook_events: Vec<HookCompletedEvent>,
    pub decision: Option<PermissionRequestDecision>,
}

#[derive(Debug, Clone)]
pub struct PostToolUseRequest {
    pub session_id: ThreadId,
    pub turn_id: String,
    pub subagent: Option<SubagentHookContext>,
    pub cwd: AbsolutePathBuf,
    pub tool_cwd: Option<PathUri>,
    pub tool_target_is_remote: Option<bool>,
    pub transcript_path: Option<PathBuf>,
    pub model: String,
    pub permission_mode: String,
    pub tool_name: String,
    pub matcher_aliases: Vec<String>,
    pub tool_use_id: String,
    pub parent_tool_use_id: Option<String>,
    pub tool_input: Value,
    pub tool_response: Value,
}

#[derive(Debug, Default)]
pub struct PostToolUseOutcome {
    pub hook_events: Vec<HookCompletedEvent>,
    pub should_block: bool,
    pub additional_contexts: Vec<crate::HookContext>,
    pub feedback_message: Option<String>,
}

#[derive(Debug, Clone)]
pub struct PreToolUseRequest {
    pub session_id: ThreadId,
    pub turn_id: String,
    pub subagent: Option<SubagentHookContext>,
    pub cwd: AbsolutePathBuf,
    pub tool_cwd: Option<PathUri>,
    pub tool_target_is_remote: Option<bool>,
    pub transcript_path: Option<PathBuf>,
    pub model: String,
    pub permission_mode: String,
    pub tool_name: String,
    pub matcher_aliases: Vec<String>,
    pub tool_use_id: String,
    pub parent_tool_use_id: Option<String>,
    pub tool_input: Value,
    pub review_only: bool,
}

#[derive(Debug, Default)]
pub struct PreToolUseOutcome {
    pub hook_events: Vec<HookCompletedEvent>,
    pub should_block: bool,
    pub block_reason: Option<String>,
    pub additional_contexts: Vec<crate::HookContext>,
    pub updated_input: Option<Value>,
}

#[derive(Debug, Clone)]
pub struct SessionEndRequest {
    pub session_id: ThreadId,
    pub turn_id: String,
    pub cwd: AbsolutePathBuf,
    pub transcript_path: Option<PathBuf>,
}

#[derive(Debug, Default)]
pub struct SessionEndOutcome {
    pub hook_events: Vec<HookCompletedEvent>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionStartSource {
    Startup,
    Resume,
    Clear,
    Compact,
    Fork,
}

impl SessionStartSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Startup => "startup",
            Self::Resume => "resume",
            Self::Clear => "clear",
            Self::Compact => "compact",
            Self::Fork => "fork",
        }
    }
}

#[derive(Debug, Clone)]
pub struct SessionStartRequest {
    pub session_id: ThreadId,
    pub cwd: AbsolutePathBuf,
    pub transcript_path: Option<PathBuf>,
    pub model: String,
    pub permission_mode: String,
    pub target: StartHookTarget,
}

#[derive(Debug, Clone)]
pub enum StartHookTarget {
    SessionStart {
        source: SessionStartSource,
    },
    SubagentStart {
        turn_id: String,
        agent_id: String,
        agent_type: String,
    },
}

#[derive(Debug, Default)]
pub struct SessionStartOutcome {
    pub hook_events: Vec<HookCompletedEvent>,
    pub should_stop: bool,
    pub stop_reason: Option<String>,
    pub additional_contexts: Vec<crate::HookContext>,
}

#[derive(Debug, Clone)]
pub struct StopRequest {
    pub session_id: ThreadId,
    pub turn_id: String,
    pub cwd: AbsolutePathBuf,
    pub transcript_path: Option<PathBuf>,
    pub model: String,
    pub permission_mode: String,
    pub request_metadata: Option<Map<String, Value>>,
    pub stop_hook_active: bool,
    pub last_assistant_message: Option<String>,
    pub target: StopHookTarget,
}

#[derive(Debug, Clone)]
pub enum StopHookTarget {
    Stop,
    MemoryConsolidation,
    SubagentStop {
        agent_id: String,
        agent_type: String,
        agent_transcript_path: Option<PathBuf>,
    },
}

#[derive(Debug, Default)]
pub struct StopOutcome {
    pub hook_events: Vec<HookCompletedEvent>,
    pub should_stop: bool,
    pub stop_reason: Option<String>,
    pub should_block: bool,
    pub block_reason: Option<String>,
    pub continuation_fragments: Vec<HookPromptFragment>,
}

#[derive(Debug, Clone)]
pub struct UserPromptSubmitRequest {
    pub session_id: ThreadId,
    pub turn_id: String,
    pub subagent: Option<SubagentHookContext>,
    pub cwd: AbsolutePathBuf,
    pub transcript_path: Option<PathBuf>,
    pub model: String,
    pub permission_mode: String,
    pub prompt: String,
}

#[derive(Debug, Default)]
pub struct UserPromptSubmitOutcome {
    pub hook_events: Vec<HookCompletedEvent>,
    pub should_stop: bool,
    pub stop_reason: Option<String>,
    pub additional_contexts: Vec<crate::HookContext>,
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelRequestStatus {
    Completed,
    Failed,
    Cancelled,
}

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "hook_event_name")]
pub enum ModelRequestHookEvent {
    PreModelRequest,
    PostModelRequest {
        status: ModelRequestStatus,
        error: Option<String>,
        token_usage: Option<TokenUsage>,
        response_id: Option<String>,
    },
}

impl ModelRequestHookEvent {
    pub fn completed(response_id: &str, token_usage: Option<&TokenUsage>) -> Self {
        Self::PostModelRequest {
            status: ModelRequestStatus::Completed,
            error: None,
            token_usage: token_usage.cloned(),
            response_id: Some(response_id.to_owned()),
        }
    }

    pub fn failed(error: &codex_protocol::error::CodexErr) -> Self {
        use codex_protocol::error::CodexErrorDetails;
        let (response_id, token_usage) = match error.details() {
            CodexErrorDetails::TurnAborted | CodexErrorDetails::Interrupted => {
                return Self::cancelled();
            }
            CodexErrorDetails::ResponseIncomplete(incomplete) => (
                incomplete.response_id.clone(),
                incomplete.token_usage.clone(),
            ),
            _ => (None, None),
        };
        Self::PostModelRequest {
            status: ModelRequestStatus::Failed,
            error: Some(error.to_string()),
            token_usage,
            response_id,
        }
    }

    pub fn cancelled() -> Self {
        Self::PostModelRequest {
            status: ModelRequestStatus::Cancelled,
            error: None,
            token_usage: None,
            response_id: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SamplingKind {
    Sampling,
    ForegroundCompaction,
    BackgroundCompaction,
}

#[derive(Clone, Debug, Serialize)]
pub struct ModelRequestHookInput {
    #[serde(skip)]
    pub lifecycle_id: uuid::Uuid,
    pub kind: SamplingKind,
    pub request_id: String,
    pub attempt_number: u32,
    pub session_id: String,
    pub thread_id: String,
    pub turn_id: String,
    pub cwd: AbsolutePathBuf,
    pub transcript_path: Option<PathBuf>,
    pub model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_type: Option<String>,
    #[serde(flatten)]
    pub event: ModelRequestHookEvent,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum HookCharge {
    Units(f64),
    Overflow,
}

impl Default for HookCharge {
    fn default() -> Self {
        Self::Units(0.0)
    }
}

#[derive(Debug, Default)]
pub struct ModelRequestHookOutcome {
    pub charge: HookCharge,
    pub invalid_price: Option<String>,
}
