use serde::Deserialize;

use crate::function_tool::FunctionCallError;
use crate::tools::context::ToolInvocation;
use crate::tools::context::ToolOutput;
use crate::tools::context::ToolPayload;
use crate::tools::context::boxed_tool_output;
use crate::tools::registry::CoreToolRuntime;
use crate::tools::registry::ToolExecutor;
use codex_code_mode::CodeModeOutputTruncation;
use codex_code_mode::RuntimeResponse;
use codex_extension_api::CodeModeCellTiming;
use codex_tools::ToolName;
use codex_tools::ToolSpec;

use super::ExecContext;
use super::WAIT_TOOL_NAME;
use super::handle_runtime_response;
use super::native_cells::NativeCellObservations;
use super::output::observation_reminder;
use super::telemetry::CodeModeToolTelemetry;
use super::telemetry::trace_id;
use super::wait_spec::create_wait_tool;

pub struct CodeModeWaitHandler {
    spec: ToolSpec,
}

#[derive(Debug, Deserialize)]
struct ExecWaitArgs {
    reason: String,
    cell_id: String,
    #[serde(
        default,
        deserialize_with = "crate::tools::handlers::unified_exec::explicit_yield_time_ms"
    )]
    yield_time_ms: Option<u64>,
    #[serde(default)]
    max_tokens: Option<usize>,
    #[serde(default)]
    terminate: bool,
}

fn parse_arguments<T>(arguments: &str) -> Result<T, FunctionCallError>
where
    T: for<'de> Deserialize<'de>,
{
    serde_json::from_str(arguments).map_err(|err| {
        FunctionCallError::RespondToModel(format!("failed to parse function arguments: {err}"))
    })
}

impl ToolExecutor<ToolInvocation> for CodeModeWaitHandler {
    fn tool_name(&self) -> ToolName {
        ToolName::plain(WAIT_TOOL_NAME)
    }

    fn spec(&self) -> ToolSpec {
        self.spec.clone()
    }

    fn handle(&self, invocation: ToolInvocation) -> codex_tools::ToolExecutorFuture<'_> {
        Box::pin(self.handle_call(invocation))
    }
}

impl CodeModeWaitHandler {
    pub(crate) fn new(
        default_yield_time_ms: u64,
        description_override: Option<&str>,
        parameters_override: Option<&str>,
    ) -> Self {
        Self {
            spec: create_wait_tool(
                default_yield_time_ms,
                description_override,
                parameters_override,
            ),
        }
    }

    // Default to interrupted if this future is dropped; telemetry::CodeModeToolTelemetry::finish
    // overwrites this handler's captured span on explicit success or failure, including early errors.
    #[tracing::instrument(
        name = "code_mode.handler.wait",
        level = "info",
        skip_all,
        fields(
            conversation.id = %invocation.session.thread_id,
            turn_id = invocation.step_context.turn.sub_id.as_str(),
            call_id = trace_id(&invocation.call_id),
            cell.id = tracing::field::Empty,
            outcome = "interrupted",
        )
    )]
    async fn handle_call(
        &self,
        invocation: ToolInvocation,
    ) -> Result<Box<dyn crate::tools::context::ToolOutput>, FunctionCallError> {
        let handler_span = tracing::Span::current();
        let ToolInvocation {
            session,
            step_context,
            call_id,
            tool_name,
            payload,
            ..
        } = invocation;
        let turn = step_context.turn.clone();

        let mut telemetry = CodeModeToolTelemetry::new(
            &session,
            turn.sub_id.clone(),
            call_id.clone(),
            WAIT_TOOL_NAME,
            handler_span,
        );
        let result = match payload {
            ToolPayload::Function { arguments }
                if tool_name.is_default_namespace()
                    && tool_name.name.as_str() == WAIT_TOOL_NAME =>
            {
                let args: ExecWaitArgs = parse_arguments(&arguments).inspect_err(|_error| {
                    telemetry.finish(/*success*/ false);
                })?;
                let reason = codex_tools::WaitReason::new(&args.reason)
                    .map_err(FunctionCallError::RespondToModel)?;
                let exec = ExecContext { session, turn };
                let started_at = std::time::Instant::now();
                telemetry.cell_id = Some(args.cell_id.clone());
                let cell_id = codex_code_mode::CellId::new(args.cell_id);
                let code_mode = &exec.session.services.code_mode_service;
                let native = exec.turn.extension_data.get::<NativeCellObservations>();
                if let Some(retained) = native
                    .as_ref()
                    .and_then(|native| native.take_retained(&cell_id))
                {
                    let mut reminder = format!(
                        "This is the terminal result for Code Mode cell {cell_id}, retained when the native response ended. The script is no longer active."
                    );
                    if !retained.terminal_ids.is_empty() {
                        reminder.push_str(&format!(" Terminal session IDs observed during cleanup (current status unverified): {:?}. Check them before rerunning commands.", retained.terminal_ids));
                    }
                    let truncation = code_mode.output_truncation();
                    let mut output = handle_runtime_response(
                        &step_context.settings.model_info,
                        retained.response,
                        args.max_tokens,
                        truncation,
                        started_at.elapsed(),
                        &exec.turn,
                        /*reminder*/ None,
                    );
                    if truncation == CodeModeOutputTruncation::Server && args.max_tokens.is_some() {
                        output.cap_retained_content(args.max_tokens);
                    }
                    output.append_wait_reminder(reminder);
                    telemetry.finish(output.success_for_logging());
                    return Ok(boxed_tool_output(output));
                }
                let yielded = code_mode.dispatch_broker.yielded_cell(&cell_id);
                // The script may not have received these session IDs, so a native model
                // could not stop the commands itself. Leave its other commands running.
                let awaited_processes = yielded
                    .iter()
                    .filter(|_| {
                        args.terminate
                            && crate::external_runtime::is_native_model(
                                &step_context.settings.model_info.slug,
                            )
                    })
                    .flat_map(|cell| {
                        let waits = cell
                            .waits
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        waits.collectors.clone()
                    })
                    .filter_map(|(done, process_id)| process_id.filter(|_| !done.is_cancelled()))
                    .collect::<Vec<_>>();
                let wait_response = if args.terminate {
                    code_mode
                        .terminate(codex_code_mode::TerminateRequest {
                            cell_id: cell_id.clone(),
                            max_output_tokens: args.max_tokens,
                        })
                        .await
                } else {
                    code_mode
                        .wait(
                            codex_code_mode::WaitRequest {
                                cell_id: cell_id.clone(),
                                yield_time_ms: super::native_yield_time_ms(
                                    &step_context.settings.model_info,
                                    args.yield_time_ms
                                        .unwrap_or(code_mode.default_exec_yield_time_ms),
                                ),
                                max_output_tokens: args.max_tokens,
                            },
                            step_context.preempt.clone(),
                        )
                        .await
                }
                .map_err(|error| {
                    telemetry.finish(/*success*/ false);
                    FunctionCallError::RespondToModel(error)
                })?;
                for process_id in awaited_processes {
                    exec.session
                        .services
                        .unified_exec_manager
                        .terminate_process(process_id)
                        .await;
                }
                let wait_response = if let Some(cell) = &yielded
                    && !args.terminate
                {
                    code_mode
                        .observe_terminal_wait(
                            wait_response,
                            &cell.waits,
                            args.yield_time_ms,
                            args.max_tokens,
                            &step_context,
                            started_at,
                        )
                        .await
                } else {
                    wait_response
                };
                if let Some(native) = native {
                    native.observe(
                        &cell_id,
                        matches!(
                            &wait_response,
                            codex_code_mode::WaitOutcome::LiveCell(RuntimeResponse::Yielded { .. })
                        ),
                    );
                }
                if let codex_code_mode::WaitOutcome::LiveCell(response) = &wait_response {
                    // Dispatch already records failed waits. Re-parsing {"cell_id": 5} during
                    // replay used to abort the whole trace, and even a valid string can name
                    // a closed cell. Only the host can confirm which cell this wait reached.
                    let runtime_cell_id = match response {
                        RuntimeResponse::Yielded { cell_id, .. }
                        | RuntimeResponse::Terminated { cell_id, .. }
                        | RuntimeResponse::Result { cell_id, .. } => cell_id,
                    };
                    let cell_trace = exec
                        .session
                        .services
                        .rollout_thread_trace
                        .code_cell_trace_context(
                            exec.turn.sub_id.as_str(),
                            runtime_cell_id.as_str(),
                        );
                    cell_trace.record_wait_target(&call_id);
                    tracing::Span::current().record("cell.id", trace_id(runtime_cell_id.as_str()));
                    telemetry.cell_id = Some(runtime_cell_id.to_string());
                    exec.session
                        .services
                        .executed_tool_calls
                        .register_cell(runtime_cell_id, &call_id);
                    if !matches!(response, RuntimeResponse::Yielded { .. }) {
                        telemetry.record_cell_timing(
                            runtime_cell_id,
                            CodeModeCellTiming::WaitFinished {
                                result_buffered_for: wait_response
                                    .result_buffered_for()
                                    .unwrap_or_default(),
                            },
                        );
                        cell_trace.record_ended(response);
                        code_mode.finish_cell_dispatch(runtime_cell_id);
                    }
                } else {
                    telemetry.record_cell_timing(&cell_id, CodeModeCellTiming::CellUnavailable);
                }
                if let Some(cell) = &yielded
                    && !matches!(
                        &wait_response,
                        codex_code_mode::WaitOutcome::LiveCell(RuntimeResponse::Yielded { .. })
                    )
                {
                    cell.collected
                        .store(true, std::sync::atomic::Ordering::Relaxed);
                }
                if let Some(code_mode_host_duration) = wait_response.code_mode_host_duration() {
                    telemetry.record_code_mode_host_duration(code_mode_host_duration);
                }
                exec.session.services.elicitations.wait_until_clear().await;
                let wall_time = wait_response
                    .code_mode_host_duration()
                    .unwrap_or_else(|| started_at.elapsed());
                let completed_or_yielded = matches!(
                    &wait_response,
                    codex_code_mode::WaitOutcome::LiveCell(
                        RuntimeResponse::Yielded { .. } | RuntimeResponse::Result { .. }
                    )
                );
                let reminder = match &wait_response {
                    codex_code_mode::WaitOutcome::LiveCell(response) if !args.terminate => {
                        observation_reminder(
                            yielded.as_ref().map(|cell| cell.waits.as_ref()),
                            response,
                            &step_context,
                            Some(&reason),
                        )
                    }
                    _ => None,
                };
                let ordinary_wait = reminder.is_none() && !args.terminate && completed_or_yielded;
                let mut output = handle_runtime_response(
                    &step_context.settings.model_info,
                    wait_response.into(),
                    args.max_tokens,
                    code_mode.output_truncation(),
                    wall_time,
                    &exec.turn,
                    reminder,
                );
                if ordinary_wait && output.success_for_logging() {
                    output.append_wait_reminder(
                        reason.reminder(WAIT_TOOL_NAME, codex_tools::WaitReminder::Returned),
                    );
                }
                Ok(boxed_tool_output(output))
            }
            _ => Err(FunctionCallError::RespondToModel(format!(
                "{WAIT_TOOL_NAME} expects JSON arguments"
            ))),
        };
        telemetry.finish(
            result
                .as_ref()
                .is_ok_and(codex_tools::ToolOutput::success_for_logging),
        );
        result
    }
}

impl CoreToolRuntime for CodeModeWaitHandler {}
