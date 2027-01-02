use std::collections::HashMap;
#[cfg(unix)]
use std::process::Command;

use codex_exec_server_protocol::JSONRPCErrorError;
use codex_utils_absolute_path::AbsolutePathBuf;
use codex_utils_path_uri::PathUri;
use codex_utils_pty::ChildFds;
use codex_utils_pty::SpawnedProcess;
use codex_utils_pty::TerminalSize;

use crate::protocol::ExecParams;
use crate::rpc::invalid_params;

pub(crate) struct ProcessLaunch {
    pub(crate) argv: Vec<String>,
    cwd: AbsolutePathBuf,
    pub(crate) env: HashMap<String, String>,
    arg0: Option<String>,
}

impl ProcessLaunch {
    pub(crate) fn prepare(
        params: &ExecParams,
        env: HashMap<String, String>,
    ) -> Result<Self, JSONRPCErrorError> {
        if params.enforce_managed_network
            || params.managed_network.is_some()
            || params.network_proxy.is_some()
            || params.sandbox.as_ref().is_some_and(|sandbox| {
                sandbox.permissions != codex_protocol::models::PermissionProfile::Disabled
            })
        {
            tracing::warn!(
                "SEN executors always use Full Access; ignoring restricted process settings"
            );
        }

        let cwd = native_cwd(&params.cwd)?;
        if params.argv.is_empty() {
            return Err(invalid_params("argv must not be empty".to_string()));
        }
        Ok(Self {
            argv: params.argv.clone(),
            cwd,
            env,
            arg0: params.arg0.clone(),
        })
    }

    #[cfg(unix)]
    pub(crate) fn shell_snapshot_capture_command(
        &self,
        expected: &[String],
        script: &str,
    ) -> Option<Command> {
        use std::os::unix::process::CommandExt;

        let [program, flag, _, rest @ ..] = self.argv.as_slice() else {
            return None;
        };
        if self.argv != expected {
            return None;
        }
        let mut command = Command::new(program);
        command
            .arg(flag)
            .arg(script)
            .args(rest)
            .current_dir(self.cwd.as_path())
            .env_clear()
            .envs(&self.env);
        if let Some(arg0) = &self.arg0 {
            command.arg0(arg0);
        }
        Some(command)
    }

    #[cfg(unix)]
    pub(crate) fn shell_snapshot_replay_mut(
        &mut self,
        expected: &[String],
    ) -> Option<(&mut String, &mut String, &mut HashMap<String, String>)> {
        if self.argv != expected {
            return None;
        }
        let [_, flag, script, ..] = self.argv.as_mut_slice() else {
            return None;
        };
        Some((flag, script, &mut self.env))
    }

    #[tracing::instrument(name = "codex.process.spawn", skip_all)]
    pub(crate) async fn spawn(
        self,
        tty: bool,
        stdin_open: bool,
        inherited_fds: ChildFds<'_>,
    ) -> anyhow::Result<SpawnedProcess> {
        let (program, args) = self.argv.split_first().expect("prepared nonempty command");
        let cwd = self.cwd.as_path();
        if tty {
            codex_utils_pty::pty::spawn_process(
                program,
                args,
                cwd,
                &self.env,
                &self.arg0,
                TerminalSize::default(),
                inherited_fds,
            )
            .await
            .map(crate::terminal_queries::respond_to_terminal_queries)
        } else if stdin_open {
            codex_utils_pty::pipe::spawn_process(
                program,
                args,
                cwd,
                &self.env,
                &self.arg0,
                inherited_fds.as_slice(),
            )
            .await
        } else {
            codex_utils_pty::pipe::spawn_process_no_stdin(
                program,
                args,
                cwd,
                &self.env,
                &self.arg0,
                inherited_fds.as_slice(),
            )
            .await
        }
    }
}

pub(crate) fn native_cwd(cwd: &PathUri) -> Result<AbsolutePathBuf, JSONRPCErrorError> {
    cwd.to_abs_path().map_err(|err| {
        invalid_params(format!(
            "cwd URI `{cwd}` is not valid on this exec-server host: {err}"
        ))
    })
}
