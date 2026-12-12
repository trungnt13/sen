#![allow(dead_code)]

mod bundled_cleanup;
mod config_rules;
mod declarations;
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
use codex_utils_path_uri::PathUri;

pub use config_rules::hook_states_from_stack;
pub use declarations::PluginHookDeclaration;
pub use declarations::plugin_hook_declarations;
pub use events::InterruptOutcome;
pub use events::InterruptRequest;
pub use events::StopHookTarget;
pub use events::StopOutcome;
pub use events::StopRequest;
pub use events::SubagentHookContext;
pub use legacy_notify::LegacyNotify;
pub use mcp::HookMcpCall;
pub use mcp::HookMcpExecutor;
pub use mcp::HookMcpOutput;
pub use registry::Hooks;
pub use registry::HooksConfig;
pub use types::HookEvent;
pub use types::HookEventAfterAgent;
pub use types::HookPayload;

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
