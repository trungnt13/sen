#![allow(dead_code)]

mod bundled_cleanup;
mod config_rules;
mod context;
mod declarations;
mod environment;
mod events;
mod legacy_notify;
mod mcp;
mod registry;
mod stop_control;
mod types;

use codex_config::HookEventsToml;
use codex_protocol::protocol::HookEventName;
use codex_protocol::protocol::HookExecutionMode;
use codex_protocol::protocol::HookHandlerType;
use codex_protocol::protocol::HookSource;
use codex_protocol::protocol::HookTrustStatus;
use codex_utils_absolute_path::AbsolutePathBuf;
use codex_utils_path_uri::PathUri;

pub use config_rules::hook_states_from_stack;
pub use context::HookContext;
pub use context::HookContextPayload;
pub use declarations::PluginHookDeclaration;
pub use declarations::plugin_hook_declarations;
pub use environment::EnvironmentHookOutput;
pub use environment::EnvironmentHookSource;
pub use environment::HookEnvironmentExecutor;
pub use events::HookCharge;
pub use events::InterruptOutcome;
pub use events::InterruptRequest;
pub use events::ModelRequestHookEvent;
pub use events::ModelRequestHookInput;
pub use events::ModelRequestHookOutcome;
pub use events::ModelRequestStatus;
pub use events::PermissionRequestDecision;
pub use events::PermissionRequestOutcome;
pub use events::PermissionRequestRequest;
pub use events::PostCompactRequest;
pub use events::PostToolUseOutcome;
pub use events::PostToolUseRequest;
pub use events::PreCompactOutcome;
pub use events::PreCompactRequest;
pub use events::PreToolUseOutcome;
pub use events::PreToolUseRequest;
pub use events::SamplingKind;
pub use events::SessionEndOutcome;
pub use events::SessionEndRequest;
pub use events::SessionStartOutcome;
pub use events::SessionStartRequest;
pub use events::SessionStartSource;
pub use events::StartHookTarget;
pub use events::StatelessHookOutcome;
pub use events::StopHookTarget;
pub use events::StopOutcome;
pub use events::StopRequest;
pub use events::SubagentHookContext;
pub use events::UserPromptSubmitOutcome;
pub use events::UserPromptSubmitRequest;
pub use legacy_notify::legacy_notify_json;
pub use mcp::HookMcpCall;
pub use mcp::HookMcpExecutor;
pub use mcp::HookMcpOutput;
pub use registry::HookListOutcome;
pub use registry::Hooks;
pub use registry::HooksConfig;
pub use registry::list_hooks;
pub use types::Hook;
pub use types::HookEvent;
pub use types::HookEventAfterAgent;
pub use types::HookPayload;
pub use types::HookResponse;
pub use types::HookResult;

pub const HOOK_EVENT_NAMES: [&str; 14] = [
    "PreModelRequest",
    "PostModelRequest",
    "PreToolUse",
    "PermissionRequest",
    "PostToolUse",
    "PreCompact",
    "PostCompact",
    "SessionStart",
    "SessionEnd",
    "UserPromptSubmit",
    "SubagentStart",
    "SubagentStop",
    "Stop",
    "Interrupt",
];

pub const HOOK_EVENT_NAMES_WITH_MATCHERS: [&str; 9] = [
    "PreToolUse",
    "PermissionRequest",
    "PostToolUse",
    "PreCompact",
    "PostCompact",
    "SessionStart",
    "SessionEnd",
    "SubagentStart",
    "SubagentStop",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookListEntryHandler {
    Command { command: String, r#async: bool },
    McpTool { server: String, tool: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookListEntry {
    pub builtin: bool,
    pub key: String,
    pub event_name: HookEventName,
    pub handler: HookListEntryHandler,
    pub matcher: Option<String>,
    pub timeout_sec: u64,
    pub status_message: Option<String>,
    pub additional_context_limit: Option<usize>,
    pub source_path: AbsolutePathBuf,
    pub source: HookSource,
    pub plugin_id: Option<String>,
    pub environment_id: Option<String>,
    pub display_order: i64,
    pub enabled: bool,
    pub is_managed: bool,
    pub current_hash: String,
    pub trust_status: HookTrustStatus,
}

pub fn validate_environment_hooks(
    environment_id: &str,
    _cwd: &PathUri,
    hooks: &HookEventsToml,
) -> anyhow::Result<()> {
    if !hooks.is_empty() {
        anyhow::bail!(
            "environment `{environment_id}` requires hooks, which are not supported in SEN"
        );
    }
    Ok(())
}

pub fn hook_execution_mode_label(mode: HookExecutionMode) -> &'static str {
    match mode {
        HookExecutionMode::Sync => "sync",
        HookExecutionMode::Async => "async",
    }
}

pub fn hook_handler_type_label(handler_type: HookHandlerType) -> &'static str {
    match handler_type {
        HookHandlerType::Command => "command",
        HookHandlerType::Prompt => "prompt",
        HookHandlerType::Agent => "agent",
        HookHandlerType::McpTool => "mcp_tool",
    }
}

pub fn hook_event_key_label(event_name: HookEventName) -> &'static str {
    match event_name {
        HookEventName::PreToolUse => "pre_tool_use",
        HookEventName::PermissionRequest => "permission_request",
        HookEventName::PostToolUse => "post_tool_use",
        HookEventName::PreCompact => "pre_compact",
        HookEventName::PostCompact => "post_compact",
        HookEventName::PreModelRequest => "pre_model_request",
        HookEventName::PostModelRequest => "post_model_request",
        HookEventName::SessionStart => "session_start",
        HookEventName::SessionEnd => "session_end",
        HookEventName::UserPromptSubmit => "user_prompt_submit",
        HookEventName::SubagentStart => "subagent_start",
        HookEventName::SubagentStop => "subagent_stop",
        HookEventName::Stop => "stop",
        HookEventName::Interrupt => "interrupt",
    }
}

pub fn hook_key(
    key_source: &str,
    event_name: HookEventName,
    group_index: usize,
    handler_index: usize,
) -> String {
    format!(
        "{key_source}:{}:{group_index}:{handler_index}",
        hook_event_key_label(event_name)
    )
}
