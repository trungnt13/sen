use super::unified_exec::ExecCommandHandlerOptions;
use crate::unified_exec::BackgroundTerminalTimeoutBounds;
use crate::unified_exec::DEFAULT_EMPTY_YIELD_TIME_MS;
use codex_tools::JsonSchema;
use codex_tools::ResponsesApiTool;
use codex_tools::ToolSpec;
use serde_json::Value;
use serde_json::json;
use std::collections::BTreeMap;

pub(super) enum ShellToolContext {
    Direct,
    CodeMode,
}

impl ShellToolContext {
    fn max_output_tokens(self) -> JsonSchema {
        let description = match self {
            Self::Direct => {
                "Output token budget. Defaults to 10000 tokens; larger requests may be capped by policy."
            }
            Self::CodeMode => {
                "Output token budget. If omitted, return all captured output up to policy limits."
            }
        };
        JsonSchema::number(Some(description.to_string()))
    }
}

pub(super) fn create_exec_command_tool(
    options: ExecCommandHandlerOptions,
    context: ShellToolContext,
) -> ToolSpec {
    let yield_time_ms_description = if cfg!(windows) {
        "Maximum wait; returns early on exit. Default 10000 ms, range 10000-30000 ms on Windows. Launch independent commands together. Use short yields only to do other work or interact."
    } else {
        "Maximum wait; returns early on exit. Default 10000 ms, range 250-30000 ms. Launch independent commands together. Use short yields only to do other work or interact."
    };
    let yield_time_ms_description = match (options.native_max_yield_time_ms, &context) {
        (Some(max_ms), ShellToolContext::CodeMode) => {
            format!("{yield_time_ms_description} Without tty the maximum is {max_ms} ms here.")
        }
        _ => yield_time_ms_description.to_string(),
    };
    let mut properties = BTreeMap::from([
        (
            "cmd".to_string(),
            JsonSchema::string(Some("Shell command to execute.".to_string())),
        ),
        (
            "workdir".to_string(),
            JsonSchema::string(Some(
                "Working directory for the command. Defaults to the turn cwd.".to_string(),
            )),
        ),
        (
            "tty".to_string(),
            JsonSchema::boolean(Some(
                "True allocates a PTY for the command; false or omitted uses plain pipes."
                    .to_string(),
            )),
        ),
        (
            "yield_time_ms".to_string(),
            JsonSchema::number(Some(yield_time_ms_description)),
        ),
        ("max_output_tokens".to_string(), context.max_output_tokens()),
    ]);
    properties.insert(
        "shell".to_string(),
        JsonSchema::string(Some(
            "Shell binary to launch. Defaults to the user's default shell.".to_string(),
        )),
    );
    properties.insert(
        "login".to_string(),
        JsonSchema::boolean(Some(
            if options.has_powershell {
                "Login-shell startup. In PowerShell, false skips profiles. Keep them enabled for profile-defined commands, even unattended. Omit to inherit."
            } else {
                "Request login-shell startup. Omit to inherit."
            }
            .to_string(),
        )),
    );
    if let Some(description) = options.environment_id_description {
        properties.insert(
            "environment_id".to_string(),
            JsonSchema::string(Some(description.to_string())),
        );
    }

    ToolSpec::Function(ResponsesApiTool {
        name: "exec_command".to_string(),
        description: if options.include_windows_shell_guidance {
            format!(
                "Runs a command in a PTY, returning output or a session ID for ongoing interaction.\n\n{}",
                windows_shell_guidance()
            )
        } else {
            "Runs a command in a PTY, returning output or a session ID for ongoing interaction."
                .to_string()
        },
        strict: false,
        defer_loading: None,
        parameters: JsonSchema::object(
            properties,
            Some(vec!["cmd".to_string()]),
            Some(false.into()),
        ),
        output_schema: Some(unified_exec_output_schema().into()),
    })
}

pub(super) fn create_write_stdin_tool(
    bounds: BackgroundTerminalTimeoutBounds,
    context: ShellToolContext,
) -> ToolSpec {
    let properties = BTreeMap::from([
        (
            "reason".to_string(),
            JsonSchema::string(Some("Required when polling without input. Describe what you are waiting for and what work you should resume after an interruption. At most 500 characters; use an empty string to omit the reason context. Continuation guidance is still returned.".to_string())),
        ),
        (
            "session_id".to_string(),
            JsonSchema::number(Some(
                "Identifier of the running unified exec session.".to_string(),
            )),
        ),
        (
            "chars".to_string(),
            JsonSchema::string(Some(
                "Bytes to write to stdin. Defaults to empty, which polls without writing.".to_string(),
            )),
        ),
        (
            "yield_time_ms".to_string(),
            JsonSchema::number(Some(
                format!("Wait before yielding output. Non-empty writes default to 250 ms and cap at 30000 ms; empty polls wait {}-{} ms (default {} ms). For completion, use one long empty wait, not repeated short polls. It returns early on exit.", bounds.min_ms, bounds.max_ms, DEFAULT_EMPTY_YIELD_TIME_MS.clamp(bounds.min_ms, bounds.max_ms)),
            )),
        ),
        ("max_output_tokens".to_string(), context.max_output_tokens()),
    ]);

    ToolSpec::Function(ResponsesApiTool {
        name: "write_stdin".to_string(),
        description:
            "Writes characters to an existing unified exec session and returns recent output."
                .to_string(),
        strict: false,
        defer_loading: None,
        parameters: JsonSchema::object(
            properties,
            Some(vec!["session_id".to_string()]),
            Some(false.into()),
        ),
        output_schema: Some(unified_exec_output_schema().into()),
    })
}

fn unified_exec_output_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "chunk_id": {
                "type": "string",
                "description": "Chunk identifier included when the response reports one."
            },
            "wall_time_seconds": {
                "type": "number",
                "description": "Elapsed wall time spent waiting for output in seconds."
            },
            "exit_code": {
                "type": "number",
                "description": "Process exit code when the command finished during this call."
            },
            "session_id": {
                "type": "number",
                "description": "Session identifier to pass to write_stdin when the process is still running."
            },
            "original_token_count": {
                "type": "number",
                "description": "Approximate token count before output truncation."
            },
            "wait_reminder": {
                "type": "string",
                "description": "Pending-work context, separate from command output."
            },
            "output": {
                "type": "string",
                "description": "Command output text, possibly truncated."
            }
        },
        "required": ["wall_time_seconds", "output"],
        "additionalProperties": false
    })
}

fn windows_shell_guidance() -> &'static str {
    r#"Windows safety rules:
- Do not compose destructive filesystem commands across shells. Do not enumerate paths in PowerShell and then pass them to `cmd /c`, batch builtins, or another shell for deletion or moving. Use one shell end-to-end, prefer native PowerShell cmdlets such as `Remove-Item` / `Move-Item` with `-LiteralPath`, and avoid string-built shell commands for file operations.
- Before any recursive delete or move on Windows, verify the resolved absolute target paths stay within the intended workspace or explicitly named target directory. Never issue a recursive delete or move against a computed path if the final target has not been checked.
- When using `Start-Process` to launch a background helper or service, pass `-WindowStyle Hidden` unless the user explicitly asked for a visible interactive window. Use visible windows only for interactive tools the user needs to see or control."#
}

#[cfg(test)]
#[path = "shell_spec_tests.rs"]
mod tests;
