/*
Module: runtimes

Concrete ToolRuntime implementations for specific tools. Each runtime stays
small and focused and reuses the orchestrator for approvals + sandbox + retry.
*/
use crate::sandboxing::SandboxPermissions;
use crate::shell::ShellType;
use codex_file_system::WindowsSandboxSelection;
#[cfg(unix)]
use codex_install_context::InstallContext;
use codex_network_proxy::PROXY_ACTIVE_ENV_KEY;
pub(crate) use codex_network_proxy::is_managed_proxy_env_var;
pub(crate) use codex_network_proxy::strip_managed_proxy_env;
use std::collections::HashMap;
use std::path::Path;

pub(crate) mod apply_patch;
pub(crate) mod unified_exec;

// Do not forward the retired sidecar path from shell environments or snapshots.
pub(crate) const PLUGIN_METRICS_OUTPUT_ENV_VAR: &str = "CODEX_PLUGIN_METRICS_OUTPUT";

pub(crate) fn exec_env_for_sandbox_permissions(
    env: &HashMap<String, String>,
    sandbox_permissions: SandboxPermissions,
) -> HashMap<String, String> {
    let mut env = env.clone();
    // Escalated commands intentionally use the original, unbrokered environment. This branch is
    // defensive cleanup for a caller that passes an environment already prepared by Codex.
    if sandbox_permissions.requires_escalated_permissions()
        && env.contains_key(PROXY_ACTIVE_ENV_KEY)
    {
        strip_managed_proxy_env(&mut env);
    }
    env
}

/// Prepends `path_entry` to `PATH`, removing duplicate and empty existing
/// entries.
///
/// Returns the updated `PATH` value when `env` was changed. Returns `None` when
/// `path_entry` is empty, leaving `env` untouched so an empty entry does not add
/// the current working directory to command lookup.
#[cfg(unix)]
fn prepend_path_entry(env: &mut HashMap<String, String>, path_entry: &str) -> Option<String> {
    if path_entry.is_empty() {
        None
    } else {
        let updated_path = match env.get("PATH") {
            Some(path) if !path.is_empty() => std::iter::once(path_entry)
                .chain(
                    path.split(':')
                        .filter(|entry| !entry.is_empty() && *entry != path_entry),
                )
                .collect::<Vec<_>>()
                .join(":"),
            _ => path_entry.to_string(),
        };
        env.insert("PATH".to_string(), updated_path.clone());
        Some(updated_path)
    }
}

/// PATH entries owned by Codex runtime setup.
///
/// These are applied to the live exec environment immediately and replayed after
/// restoring a shell snapshot, unless the user explicitly overrides `PATH`.
#[derive(Debug, Default, Eq, PartialEq)]
pub(crate) struct RuntimePathPrepends {
    entries: Vec<String>,
}

impl RuntimePathPrepends {
    #[cfg(unix)]
    pub(crate) fn prepend(&mut self, env: &mut HashMap<String, String>, path_entry: &Path) {
        let path_entry = path_entry.to_string_lossy().to_string();
        if prepend_path_entry(env, &path_entry).is_some() {
            self.entries.retain(|entry| entry != &path_entry);
            self.entries.push(path_entry);
        }
    }

    fn shell_exports_after_snapshot(
        &self,
        explicit_env_overrides: &HashMap<String, String>,
    ) -> String {
        if explicit_env_overrides.contains_key("PATH") {
            return String::new();
        }

        self.entries
            .iter()
            .filter(|entry| !entry.is_empty())
            .map(|entry| {
                let entry = shell_single_quote(entry);
                format!(
                    "if [ -n \"${{PATH:-}}\" ]; then export PATH='{entry}':\"$PATH\"; else export PATH='{entry}'; fi"
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

#[cfg(unix)]
pub(crate) fn apply_package_path_prepend(
    env: &mut HashMap<String, String>,
    runtime_path_prepends: &mut RuntimePathPrepends,
) {
    let Some(path_dir) = InstallContext::current()
        .package_layout
        .as_ref()
        .and_then(|package_layout| package_layout.path_dir.as_ref())
    else {
        return;
    };

    runtime_path_prepends.prepend(env, path_dir.as_path());
}

pub(crate) fn prepare_powershell_command_for_windows_sandbox(
    command: &[String],
    shell_type: Option<&ShellType>,
    sandbox_requested: bool,
    windows_sandbox: WindowsSandboxSelection,
    environment_is_remote: bool,
) -> Vec<String> {
    prepare_powershell_command_for_windows_sandbox_with_fallback(
        command,
        shell_type,
        sandbox_requested,
        windows_sandbox,
        environment_is_remote,
        codex_shell_command::shell_detect::fallback_powershell_shell_for_windows_sandbox,
    )
}

fn prepare_powershell_command_for_windows_sandbox_with_fallback(
    command: &[String],
    shell_type: Option<&ShellType>,
    sandbox_requested: bool,
    windows_sandbox: WindowsSandboxSelection,
    environment_is_remote: bool,
    find_fallback: impl FnOnce(&Path) -> Option<codex_shell_command::shell_detect::DetectedShell>,
) -> Vec<String> {
    if shell_type != Some(&ShellType::PowerShell)
        || !sandbox_requested
        || !matches!(
            windows_sandbox,
            WindowsSandboxSelection::Elevated | WindowsSandboxSelection::Mxc
        )
        || command.is_empty()
    {
        return command.to_vec();
    }

    let mut command = command.to_vec();
    if !environment_is_remote && let Some(fallback) = find_fallback(Path::new(&command[0])) {
        command[0] = fallback.shell_path.to_string_lossy().to_string();
    }

    if windows_sandbox != WindowsSandboxSelection::Elevated
        || command[1..]
            .iter()
            .any(|arg| arg.eq_ignore_ascii_case("-NoProfile"))
    {
        return command;
    }

    // The elevated Windows sandbox runs as a dedicated sandbox account while
    // HOME/USERPROFILE may still point at the real user profile. Loading
    // PowerShell profiles in that mixed context is not a valid login shell.
    command.insert(1, "-NoProfile".to_string());
    command
}

fn shell_single_quote(input: &str) -> String {
    input.replace('\'', r#"'"'"'"#)
}

#[cfg(test)]
mod prepare_powershell_command_tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn inserts_no_profile_for_elevated_windows_sandbox() {
        let command = vec![
            "powershell.exe".to_string(),
            "-Command".to_string(),
            "Write-Output ok".to_string(),
        ];

        let rewritten = prepare_powershell_command_for_windows_sandbox(
            &command,
            Some(&ShellType::PowerShell),
            /*sandbox_requested*/ true,
            WindowsSandboxSelection::Elevated,
            /*environment_is_remote*/ false,
        );

        assert_eq!(
            rewritten,
            vec![
                "powershell.exe".to_string(),
                "-NoProfile".to_string(),
                "-Command".to_string(),
                "Write-Output ok".to_string(),
            ]
        );
    }

    #[test]
    fn inserts_no_profile_before_encoded_command() {
        let command = vec![
            "powershell.exe".to_string(),
            "-EncodedCommand".to_string(),
            "VwByAGkAdABlAC0ATwB1AHQAcAB1AHQAIABvAGsA".to_string(),
        ];

        let rewritten = prepare_powershell_command_for_windows_sandbox(
            &command,
            Some(&ShellType::PowerShell),
            /*sandbox_requested*/ true,
            WindowsSandboxSelection::Elevated,
            /*environment_is_remote*/ false,
        );

        assert_eq!(
            rewritten,
            vec![
                "powershell.exe".to_string(),
                "-NoProfile".to_string(),
                "-EncodedCommand".to_string(),
                "VwByAGkAdABlAC0ATwB1AHQAcAB1AHQAIABvAGsA".to_string(),
            ]
        );
    }

    #[test_case::test_case(WindowsSandboxSelection::Elevated; "elevated")]
    #[test_case::test_case(WindowsSandboxSelection::Mxc; "mxc")]
    fn preserves_existing_no_profile(windows_sandbox: WindowsSandboxSelection) {
        let command = vec![
            "pwsh.exe".to_string(),
            "-NoProfile".to_string(),
            "-Command".to_string(),
            "Write-Output ok".to_string(),
        ];

        let rewritten = prepare_powershell_command_for_windows_sandbox(
            &command,
            Some(&ShellType::PowerShell),
            /*sandbox_requested*/ true,
            windows_sandbox,
            /*environment_is_remote*/ false,
        );

        assert_eq!(rewritten, command);
    }

    #[test]
    fn leaves_legacy_restricted_token_backend_alone() {
        let command = vec![
            r"C:\Program Files\WindowsApps\Microsoft.PowerShell_7.6.4.0_x64__8wekyb3d8bbwe\pwsh.exe"
                .to_string(),
            "-Command".to_string(),
            "Write-Output ok".to_string(),
        ];

        let rewritten = prepare_powershell_command_for_windows_sandbox(
            &command,
            Some(&ShellType::PowerShell),
            /*sandbox_requested*/ true,
            WindowsSandboxSelection::RestrictedToken,
            /*environment_is_remote*/ false,
        );

        assert_eq!(rewritten, command);
    }

    #[test_case::test_case(WindowsSandboxSelection::Elevated; "elevated")]
    #[test_case::test_case(WindowsSandboxSelection::Mxc; "mxc")]
    fn leaves_unsandboxed_attempts_alone(windows_sandbox: WindowsSandboxSelection) {
        let command = vec![
            r"C:\Program Files\WindowsApps\Microsoft.PowerShell_7.6.4.0_x64__8wekyb3d8bbwe\pwsh.exe"
                .to_string(),
            "-Command".to_string(),
            "Write-Output ok".to_string(),
        ];

        let rewritten = prepare_powershell_command_for_windows_sandbox(
            &command,
            Some(&ShellType::PowerShell),
            /*sandbox_requested*/ false,
            windows_sandbox,
            /*environment_is_remote*/ false,
        );

        assert_eq!(rewritten, command);
    }

    #[test_case::test_case(WindowsSandboxSelection::Elevated; "elevated")]
    #[test_case::test_case(WindowsSandboxSelection::Mxc; "mxc")]
    fn leaves_non_powershell_alone(windows_sandbox: WindowsSandboxSelection) {
        let command = vec![
            "/bin/bash".to_string(),
            "-lc".to_string(),
            "echo ok".to_string(),
        ];

        let rewritten = prepare_powershell_command_for_windows_sandbox(
            &command,
            Some(&ShellType::Bash),
            /*sandbox_requested*/ true,
            windows_sandbox,
            /*environment_is_remote*/ false,
        );

        assert_eq!(rewritten, command);
    }
    #[test_case::test_case(WindowsSandboxSelection::Elevated, &["-NoProfile", "-Command", "Write-Output ok"]; "elevated")]
    #[test_case::test_case(WindowsSandboxSelection::Mxc, &["-Command", "Write-Output ok"]; "mxc")]
    fn local_sandboxed_powershell_uses_discovered_fallback(
        windows_sandbox: WindowsSandboxSelection,
        expected_args: &[&str],
    ) {
        let command = vec![
            r"C:\Program Files\WindowsApps\Microsoft.PowerShell_7.6.4.0_x64__8wekyb3d8bbwe\pwsh.exe"
                .to_string(),
            "-Command".to_string(),
            "Write-Output ok".to_string(),
        ];
        let fallback_path = std::path::PathBuf::from(r"C:\Program Files\PowerShell\7\pwsh.exe");

        let rewritten = prepare_powershell_command_for_windows_sandbox_with_fallback(
            &command,
            Some(&ShellType::PowerShell),
            /*sandbox_requested*/ true,
            windows_sandbox,
            /*environment_is_remote*/ false,
            |_| {
                Some(codex_shell_command::shell_detect::DetectedShell {
                    shell_type: ShellType::PowerShell,
                    shell_path: fallback_path.clone(),
                })
            },
        );

        assert_eq!(
            rewritten,
            vec![fallback_path.to_string_lossy().to_string()]
                .into_iter()
                .chain(expected_args.iter().map(std::string::ToString::to_string))
                .collect::<Vec<_>>()
        );
    }

    #[test_case::test_case(WindowsSandboxSelection::Elevated, &["-NoProfile", "-Command", "Write-Output ok"]; "elevated")]
    #[test_case::test_case(WindowsSandboxSelection::Mxc, &["-Command", "Write-Output ok"]; "mxc")]
    fn remote_sandboxed_powershell_keeps_remote_store_path(
        windows_sandbox: WindowsSandboxSelection,
        expected_args: &[&str],
    ) {
        let command = vec![
            r"C:\Program Files\WindowsApps\Microsoft.PowerShell_7.6.4.0_x64__8wekyb3d8bbwe\pwsh.exe"
                .to_string(),
            "-Command".to_string(),
            "Write-Output ok".to_string(),
        ];

        let mut discovery_called = false;
        let rewritten = prepare_powershell_command_for_windows_sandbox_with_fallback(
            &command,
            Some(&ShellType::PowerShell),
            /*sandbox_requested*/ true,
            windows_sandbox,
            /*environment_is_remote*/ true,
            |_| {
                discovery_called = true;
                Some(codex_shell_command::shell_detect::DetectedShell {
                    shell_type: ShellType::PowerShell,
                    shell_path: std::path::PathBuf::from(r"C:\Program Files\PowerShell\7\pwsh.exe"),
                })
            },
        );

        assert!(!discovery_called);
        assert_eq!(
            rewritten,
            vec![command[0].clone()]
                .into_iter()
                .chain(expected_args.iter().map(std::string::ToString::to_string))
                .collect::<Vec<_>>()
        );
    }
}

#[cfg(all(test, unix))]
#[path = "mod_tests.rs"]
mod tests;
