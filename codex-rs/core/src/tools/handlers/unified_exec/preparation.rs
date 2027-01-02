//! Resolves exec arguments against the selected environment and effective turn permissions.
//! The live handler emits its skill event between parsing and preparation.

use super::ExecCommandArgs;
use super::ExecCommandWorkdirArgs;
use super::ResolvedCommand;
use super::get_command;
use crate::exec::DEFAULT_EXEC_COMMAND_TIMEOUT_MS;
use crate::function_tool::FunctionCallError;
use crate::session::session::Session;
use crate::session::step_context::StepContext;
use crate::session::turn_context::TurnEnvironment;
use crate::tools::handlers::parse_arguments;
use codex_features::Feature;
use codex_shell_command::shell_detect::detect_shell_type;
use codex_utils_absolute_path::AbsolutePathBuf;
use codex_utils_path_uri::PathConvention;
use codex_utils_path_uri::PathUri;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

#[derive(Clone, Copy)]
pub(crate) enum ExecCommandLifetime {
    Interactive,
    OneShot,
}

/// Command details available before the live handler reserves a process.
#[derive(Debug)]
pub(crate) struct PreparedExecCommand {
    pub(crate) turn_environment: TurnEnvironment,
    pub(crate) resolved: ResolvedCommand,
    pub(crate) raw_command: String,
    pub(crate) cwd: PathUri,
    pub(crate) tty: bool,
    pub(crate) yield_time_ms: u64,
    pub(crate) max_output_tokens: Option<usize>,
    pub(crate) completion_timeout: Option<Duration>,
}

pub(crate) struct ParsedExecCommand<'a> {
    session: &'a Session,
    step: &'a StepContext,
    environment: &'a TurnEnvironment,
    pub(super) args: ExecCommandArgs,
    pub(super) cwd: PathUri,
    pub(super) native_cwd: Option<AbsolutePathBuf>,
}

impl<'a> ParsedExecCommand<'a> {
    /// Resolve this call's workdir and arguments using the executor selected by the caller.
    pub(crate) fn parse(
        arguments: &str,
        session: &'a Session,
        step: &'a StepContext,
        turn_environment: &'a TurnEnvironment,
    ) -> Result<Self, FunctionCallError> {
        let workdir: ExecCommandWorkdirArgs = parse_arguments(arguments)?;
        let cwd = workdir.resolve_cwd(turn_environment)?;
        // An executor's foreign cwd cannot resolve host-native permission path fields.
        let native_cwd = (cwd.infer_path_convention() == Some(PathConvention::native()))
            .then(|| cwd.to_abs_path().ok())
            .flatten();
        let args: ExecCommandArgs = parse_arguments(arguments)?;
        if args.tty && !session.features().enabled(Feature::UnifiedExecTty) {
            return Err(FunctionCallError::RespondToModel(
                "TTY execution is disabled by config; omit `tty` or set it to false.".to_string(),
            ));
        }
        Ok(Self {
            session,
            step,
            environment: turn_environment,
            args,
            cwd,
            native_cwd,
        })
    }

    pub(crate) fn prepare(
        self,
        lifetime: ExecCommandLifetime,
    ) -> Result<PreparedExecCommand, FunctionCallError> {
        let Self {
            session,
            step,
            environment: turn_environment,
            mut args,
            cwd,
            ..
        } = self;
        // Remote environments may use a different OS and must build commands with their native
        // shell; fall back to the session shell when the environment did not report one.
        let shell = turn_environment
            .shell
            .clone()
            .map(Arc::new)
            .unwrap_or_else(|| session.user_shell());
        // TODO(anp): Resolve requested shells in remote environments instead of restricting
        // commands to the reported default shell.
        if turn_environment.environment().is_remote()
            && let Some(requested_shell) = args.shell.take()
        {
            let Some(remote_shell) = turn_environment.shell.as_ref() else {
                return Err(FunctionCallError::RespondToModel(format!(
                    "environment `{}` does not report a shell",
                    step.environment_name(turn_environment)?
                )));
            };
            if detect_shell_type(Path::new(&requested_shell)) != Some(remote_shell.shell_type) {
                return Err(FunctionCallError::RespondToModel(format!(
                    "environment `{}` only supports `{}`",
                    step.environment_name(turn_environment)?,
                    remote_shell.name()
                )));
            }
        }
        let resolved_command =
            get_command(&args, shell, turn_environment.config().allow_login_shell)
                .map_err(FunctionCallError::RespondToModel)?;
        let completion_timeout = match lifetime {
            ExecCommandLifetime::Interactive => None,
            ExecCommandLifetime::OneShot => {
                args.tty = false;
                Some(Duration::from_millis(
                    args.timeout_ms.unwrap_or(DEFAULT_EXEC_COMMAND_TIMEOUT_MS),
                ))
            }
        };

        Ok(PreparedExecCommand {
            turn_environment: turn_environment.clone(),
            resolved: resolved_command,
            raw_command: args.cmd,
            yield_time_ms: args.yield_time_ms.unwrap_or(10_000),
            max_output_tokens: args.max_output_tokens,
            completion_timeout,
            cwd,
            tty: args.tty,
        })
    }
}
