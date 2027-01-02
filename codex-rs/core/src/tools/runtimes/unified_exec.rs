//! Launches shell commands without changing their execution permissions.

use std::collections::HashMap;

use codex_features::Feature;
use codex_shell_command::powershell::prefix_powershell_script_with_utf8;

use crate::shell::ShellType;
use crate::tools::context::ToolCtx;
use crate::tools::handlers::unified_exec::preparation::PreparedExecCommand;
use crate::tools::runtimes::RuntimePathPrepends;
use crate::unified_exec::UnifiedExecError;
use crate::unified_exec::UnifiedExecProcess;
use crate::unified_exec::UnifiedExecProcessManager;
use crate::unified_exec::process_manager::ExecRequest;
use crate::unified_exec::process_manager::ExecServerEnvConfig;

mod launch;

pub(crate) async fn launch_command(
    manager: &UnifiedExecProcessManager,
    prepared: &PreparedExecCommand,
    process_id: i32,
    mut env: HashMap<String, String>,
    exec_server_env_config: ExecServerEnvConfig,
    shell_snapshot: Option<codex_exec_server::ShellSnapshotRequest>,
    explicit_env_overrides: &HashMap<String, String>,
    ctx: &ToolCtx,
) -> Result<UnifiedExecProcess, UnifiedExecError> {
    let base_command = &prepared.resolved.command;
    let requested_shell = &prepared.resolved.shell.shell;
    #[cfg(unix)]
    let environment_is_remote = prepared.turn_environment.environment().is_remote();
    #[cfg(unix)]
    let runtime_path_prepends = {
        let mut runtime_path_prepends = RuntimePathPrepends::default();
        if !environment_is_remote {
            crate::tools::runtimes::apply_package_path_prepend(
                &mut env,
                &mut runtime_path_prepends,
            );
        }
        runtime_path_prepends
    };
    #[cfg(not(unix))]
    let runtime_path_prepends = RuntimePathPrepends::default();
    // Restore the executor's PATH directories inside the shell so nested commands can
    // still find bundled tools even if login startup clears the inherited PATH.
    // `base_command` already carries the requested login mode; keep it if setup is unavailable.
    // `raw_command` is the raw script the helper needs to prepend setup inside that same shell.
    let mut command = base_command.to_vec();
    if ctx.session.enabled(Feature::LoginShellPackagePath)
        && prepared.resolved.shell.is_posix_login()
        && !explicit_env_overrides.contains_key("PATH")
        && let Ok(info) = prepared.turn_environment.environment().info().await
        && let Some(command_with_path_prepends) = prepared
            .resolved
            .shell
            .derive_exec_args_with_path_prepends(&prepared.raw_command, &info.prepend_path_dirs)
    {
        command = command_with_path_prepends;
    }
    if shell_snapshot.is_some() {
        let exports = runtime_path_prepends.shell_exports_after_snapshot(&explicit_env_overrides);
        if !exports.is_empty()
            && let Some(script) = command.get_mut(2)
        {
            *script = format!("{exports}\n{script}");
        }
    }
    let command = if requested_shell.shell_type == ShellType::PowerShell {
        prefix_powershell_script_with_utf8(&command)
    } else {
        command
    };
    let request = ExecRequest {
        argv: command,
        cwd: prepared.cwd.clone(),
        env,
        arg0: None,
        exec_server_env_config: Some(exec_server_env_config),
        exec_server_shell_snapshot: shell_snapshot,
    };
    if prepared.completion_timeout.is_none() && ctx.cancellation_token.is_cancelled() {
        return Err(UnifiedExecError::Cancelled);
    }
    let launch = manager.open_session_with_exec_env(process_id, ctx, request, prepared);
    launch::with_launch_failure_events(launch, prepared, ctx).await
}
