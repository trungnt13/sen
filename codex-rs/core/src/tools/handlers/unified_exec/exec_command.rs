use std::sync::Arc;

use crate::function_tool::FunctionCallError;
use crate::maybe_emit_implicit_skill_invocation;
use crate::session::session::Session;
use crate::tools::context::AbortedToolOutput;
use crate::tools::context::ExecCommandToolOutput;
use crate::tools::context::ToolCallSource;
use crate::tools::context::ToolEnvironments;
use crate::tools::context::ToolInvocation;
use crate::tools::context::ToolPayload;
use crate::tools::context::boxed_tool_output;
use crate::tools::handlers::ToolEnvironmentArgs;
use crate::tools::handlers::apply_patch::intercept_apply_patch;
use crate::tools::handlers::function_tool_environment;
use crate::tools::handlers::selected_executor;
use crate::tools::registry::CoreToolRuntime;
use crate::tools::registry::ToolExecutor;
use crate::tools::registry::ToolTelemetryTags;
use crate::unified_exec::ExecCommandRequest;
use crate::unified_exec::UnifiedExecContext;
use crate::unified_exec::UnifiedExecError;
use crate::unified_exec::UnifiedExecProcessManager;
use crate::unified_exec::generate_chunk_id;
use crate::unified_exec::output::CapturedStream;
use codex_features::Feature;
use codex_otel::EXEC_COMMAND_INITIAL_OUTPUT_COLLECTION_COUNT_METRIC;
use codex_otel::EXEC_COMMAND_INITIAL_OUTPUT_COLLECTION_TOTAL_METRIC;
use codex_otel::SessionTelemetry;
use codex_otel::TOOL_CALL_UNIFIED_EXEC_METRIC;
use codex_tools::JsonSchema;
use codex_tools::ToolName;
use codex_tools::ToolSpec;
use codex_utils_output_truncation::approx_token_count;
use codex_utils_string::truncate_middle_chars;

use super::super::shell_spec::ShellToolContext;
use super::super::shell_spec::create_exec_command_tool;
use super::preparation::ExecCommandLifetime;
use super::preparation::ParsedExecCommand;

// A byte limit is a conservative hard token bound even for byte-fallback tokenizers.
const EXEC_COMMAND_REJECTION_MAX_BYTES: usize = 900;

#[derive(Clone, Copy, Default)]
pub(crate) struct ExecCommandHandlerOptions {
    pub(crate) allow_tty: bool,
    pub(crate) exec_permission_approvals_enabled: bool,
    pub(crate) environment_id_description: Option<&'static str>,
    pub(crate) include_windows_shell_guidance: bool,
    pub(crate) has_powershell: bool,
}

pub struct ExecCommandHandler {
    options: ExecCommandHandlerOptions,
    lifetime: ExecCommandLifetime,
}

impl Default for ExecCommandHandler {
    fn default() -> Self {
        Self {
            lifetime: ExecCommandLifetime::Interactive,
            options: ExecCommandHandlerOptions {
                allow_tty: true,
                include_windows_shell_guidance: cfg!(windows),
                has_powershell: crate::shell::default_user_shell().shell_type
                    == crate::shell::ShellType::PowerShell,
                ..Default::default()
            },
        }
    }
}

impl ExecCommandHandler {
    pub(crate) fn new(options: ExecCommandHandlerOptions) -> Self {
        Self {
            options,
            lifetime: ExecCommandLifetime::Interactive,
        }
    }

    pub(crate) fn one_shot(options: ExecCommandHandlerOptions) -> Self {
        Self {
            options,
            lifetime: ExecCommandLifetime::OneShot,
        }
    }

    fn spec_for(&self, context: ShellToolContext) -> ToolSpec {
        let spec = create_exec_command_tool(self.options, context);
        let mut spec = match self.lifetime {
            ExecCommandLifetime::Interactive => spec,
            ExecCommandLifetime::OneShot => one_shot_exec_command_spec(spec),
        };
        if !self.options.allow_tty
            && let ToolSpec::Function(spec) = &mut spec
        {
            spec.parameters
                .properties
                .get_or_insert_default()
                .remove("tty");
        }
        spec
    }
}

impl ToolExecutor<ToolInvocation> for ExecCommandHandler {
    fn tool_name(&self) -> ToolName {
        ToolName::plain("exec_command")
    }

    fn spec(&self) -> ToolSpec {
        self.spec_for(ShellToolContext::Direct)
    }

    fn supports_parallel_tool_calls(&self) -> bool {
        true
    }

    fn handle(&self, invocation: ToolInvocation) -> codex_tools::ToolExecutorFuture<'_> {
        Box::pin(self.handle_call(invocation))
    }
}

impl ExecCommandHandler {
    async fn handle_call(
        &self,
        invocation: ToolInvocation,
    ) -> Result<Box<dyn crate::tools::context::ToolOutput>, FunctionCallError> {
        let started = std::time::Instant::now();
        let ToolInvocation {
            environments,
            session,
            step_context,
            cancellation_token,
            tracker,
            call_id,
            payload,
            ..
        } = invocation;

        let arguments = match payload {
            ToolPayload::Function { arguments } => arguments,
            _ => {
                return Err(FunctionCallError::RespondToModel(
                    "exec_command handler received unsupported payload".to_string(),
                ));
            }
        };

        let manager: &UnifiedExecProcessManager = &session.services.unified_exec_manager;
        let mut context = UnifiedExecContext::new(
            session.clone(),
            step_context.clone(),
            cancellation_token,
            call_id.to_string(),
        );
        let turn_environment = selected_executor(&environments, &step_context.environments)?;
        let parsed =
            ParsedExecCommand::parse(&arguments, &session, &step_context, turn_environment)?;
        maybe_emit_implicit_skill_invocation(
            &session,
            &step_context,
            &parsed.args.cmd,
            &parsed.cwd,
            parsed.native_cwd.as_ref(),
            &turn_environment.selection.environment_id,
        )
        .await;
        if matches!(self.lifetime, ExecCommandLifetime::Interactive)
            && !parsed.args.tty
            && parsed.args.yield_time_ms.is_some()
            && let ToolCallSource::CodeMode { cell_id, .. } = &invocation.source
        {
            context.terminal_wait_cell = Some(cell_id.clone());
        }
        let prepared = parsed.prepare(self.lifetime)?;
        let max_output_tokens = prepared.max_output_tokens;
        let fs = prepared.turn_environment.environment().get_filesystem();
        let aborted = || {
            boxed_tool_output(AbortedToolOutput::exec_command(
                started.elapsed().as_secs_f32().max(0.1),
            ))
        };
        let intercepted_patch = intercept_apply_patch(
            &prepared.resolved.command,
            &prepared.cwd,
            &prepared.turn_environment,
            context.session.clone(),
            Arc::clone(&context.step_context),
            context.cancellation_token.clone(),
            Some(&tracker),
            &context.call_id,
            "exec_command",
        )
        .await;
        let intercepted_patch = match intercepted_patch {
            Err(FunctionCallError::Blocked(_)) if context.cancellation_token.is_cancelled() => {
                return Ok(aborted());
            }
            result => result?,
        };
        if let Some(content) = intercepted_patch {
            return Ok(boxed_tool_output(ExecCommandToolOutput {
                wait_reminder: None,
                event_call_id: String::new(),
                chunk_id: String::new(),
                wall_time: std::time::Duration::ZERO,
                raw_output: CapturedStream {
                    text: content,
                    omitted_bytes: 0,
                },
                truncation_policy: step_context.settings.model_info.truncation_policy.into(),
                max_output_tokens,
                process_id: None,
                exit_code: None,
                original_token_count: None,
            }));
        }

        emit_unified_exec_tty_metric(&step_context.session_telemetry, prepared.tty);
        crate::tools::lifecycle::notify_command_start(
            context.session.as_ref(),
            context.step_context.turn.as_ref(),
            &context.call_id,
            &prepared.resolved.command,
            &prepared.cwd,
            fs.as_ref(),
        )
        .await;
        // Preparation can be cancelled. Reserve a process only once it is done.
        if prepared.completion_timeout.is_none() && context.cancellation_token.is_cancelled() {
            return Ok(aborted());
        }
        let reservation = manager.reserve_process_id().await;
        let request = ExecCommandRequest {
            network: context
                .step_context
                .turn
                .network_for(prepared.turn_environment.permission_profile())
                .cloned(),
            prepared,
            reservation,
        };
        let result = match request.prepared.completion_timeout {
            Some(timeout) => {
                UnifiedExecProcessManager::exec_command_to_completion(request, &context, timeout)
                    .await
            }
            None => manager.exec_command(request, &context).await,
        };
        match result {
            Ok(response) => {
                if response.is_quiet_wait() {
                    step_context
                        .turn
                        .record_system1_quiet_wait(&invocation.source);
                }
                let tags = [shell_snapshot_mode_tag(&session)];
                step_context.session_telemetry.counter(
                    EXEC_COMMAND_INITIAL_OUTPUT_COLLECTION_TOTAL_METRIC,
                    response.wall_time.as_millis().min(i64::MAX as u128) as i64,
                    &tags,
                );
                step_context.session_telemetry.counter(
                    EXEC_COMMAND_INITIAL_OUTPUT_COLLECTION_COUNT_METRIC,
                    /*inc*/ 1,
                    &tags,
                );
                Ok(boxed_tool_output(response))
            }
            Err(UnifiedExecError::Cancelled) => Ok(aborted()),
            Err(UnifiedExecError::SandboxDenied {
                output,
                original_token_count,
                output_omitted_bytes,
                ..
            }) => {
                let output_text = output.aggregated_output.text;
                let original_token_count =
                    original_token_count.unwrap_or_else(|| approx_token_count(&output_text));
                Ok(boxed_tool_output(ExecCommandToolOutput {
                    wait_reminder: None,
                    event_call_id: context.call_id.clone(),
                    chunk_id: generate_chunk_id(),
                    wall_time: output.duration,
                    raw_output: CapturedStream {
                        text: output_text,
                        omitted_bytes: output_omitted_bytes.map_or(0, std::num::NonZeroUsize::get),
                    },
                    truncation_policy: step_context.settings.model_info.truncation_policy.into(),
                    max_output_tokens,
                    // Sandbox denial is terminal, so there is no live
                    // process for write_stdin to resume.
                    process_id: None,
                    exit_code: Some(output.exit_code),
                    original_token_count: Some(original_token_count),
                }))
            }
            Err(err) => {
                let message = format!("exec_command failed: {err:?}");
                Err(FunctionCallError::RespondToModel(truncate_middle_chars(
                    &message,
                    EXEC_COMMAND_REJECTION_MAX_BYTES,
                )))
            }
        }
    }
}

fn one_shot_exec_command_spec(spec: ToolSpec) -> ToolSpec {
    let ToolSpec::Function(mut spec) = spec else {
        unreachable!("exec_command has a function schema");
    };
    spec.description = spec.description.replacen(
        "Runs a command in a PTY, returning output or a session ID for ongoing interaction.",
        "Runs a command to completion and returns its output. The process is terminated on timeout or cancellation and cannot be resumed.",
        1,
    );
    let properties = spec.parameters.properties.get_or_insert_default();
    properties.remove("tty");
    properties.remove("yield_time_ms");
    properties.insert(
        "timeout_ms".to_string(),
        JsonSchema::number(Some(
            "Maximum command runtime. Defaults to 10000 ms.".to_string(),
        )),
    );
    spec.output_schema = spec.output_schema.map(|schema| {
        let mut schema = schema.into_value();
        if let Some(output_properties) = schema
            .get_mut("properties")
            .and_then(serde_json::Value::as_object_mut)
        {
            output_properties.remove("session_id");
        }
        schema.into()
    });
    ToolSpec::Function(spec)
}

impl CoreToolRuntime for ExecCommandHandler {
    fn code_mode_spec(&self) -> Option<ToolSpec> {
        let mut spec = self.spec_for(ShellToolContext::CodeMode);
        if matches!(self.lifetime, ExecCommandLifetime::Interactive)
            && let ToolSpec::Function(tool) = &mut spec
        {
            tool.description.push_str(
                r#" Start independent commands together (Promise.all). Report order does not imply execution order. Yield early for other work, interaction or progress that needs judgment.
If only completion matters, collect in the launch cell, not a separate call to exec:
const r = await tools.exec_command({cmd});
text(r.session_id ? [r.output, await tools.write_stdin({session_id:r.session_id, chars:"", reason:"Collect final result"})] : r);"#,
            );
        }
        Some(spec)
    }

    fn telemetry_tags(&self, invocation: &ToolInvocation) -> ToolTelemetryTags {
        let (key, mode) = shell_snapshot_mode_tag(&invocation.session);
        vec![(key, mode.to_string())]
    }

    fn environments_for_input(
        &self,
        invocation: &ToolInvocation,
    ) -> Result<ToolEnvironments, FunctionCallError> {
        function_tool_environment(invocation, |args: ToolEnvironmentArgs| args.environment_id)
    }

    fn matches_kind(&self, payload: &ToolPayload) -> bool {
        matches!(payload, ToolPayload::Function { .. })
    }
}

fn shell_snapshot_mode_tag(session: &Session) -> (&'static str, &'static str) {
    // Record the configured mode so fallback calls remain in their rollout cohort.
    // This does not indicate whether the command actually used a snapshot.
    let mode = if session.enabled(Feature::ShellSnapshotV2) {
        "v2"
    } else if session.enabled(Feature::ShellSnapshot) {
        "v1"
    } else {
        "disabled"
    };
    ("shell_snapshot_mode", mode)
}

fn emit_unified_exec_tty_metric(session_telemetry: &SessionTelemetry, tty: bool) {
    session_telemetry.counter(
        TOOL_CALL_UNIFIED_EXEC_METRIC,
        /*inc*/ 1,
        &[("tty", if tty { "true" } else { "false" })],
    );
}
