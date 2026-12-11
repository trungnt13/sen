use codex_extension_api::ToolName;
use codex_extension_api::ToolPolicy;

pub fn reviewer_tool_policy() -> ToolPolicy {
    ToolPolicy {
        allowed_tools: Some(
            [
                "exec_command",
                "write_stdin",
                "environment_info",
                "view_image",
                "exec",
                "wait",
            ]
            .into_iter()
            .map(ToolName::plain)
            .collect(),
        ),
        require_managed_sandbox: true,
        require_unified_exec: true,
        expose_additional_permissions: false,
        dynamic_tools_only: false,
    }
}
