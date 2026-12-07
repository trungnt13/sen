use crate::function_tool::FunctionCallError;
use crate::tools::context::AbortedToolOutput;
use crate::tools::context::ToolEnvironments;
use crate::tools::context::ToolInvocation;
use crate::tools::context::ToolPayload;
use crate::tools::context::boxed_tool_output;
use crate::tools::handlers::parse_arguments;
use crate::tools::registry::CoreToolRuntime;
use crate::tools::registry::LiveEnvironmentResolver;
use crate::tools::registry::PostToolUsePayload;
use crate::tools::registry::PreToolUsePayload;
use crate::tools::registry::ToolExecutor;
use crate::tools::sandboxing::ToolError;
use crate::unified_exec::BackgroundTerminalTimeoutBounds;
use crate::unified_exec::UnifiedExecContext;
use crate::unified_exec::UnifiedExecError;
use crate::unified_exec::WriteStdinInteractionEvent;
use crate::unified_exec::WriteStdinRequest;
use codex_tools::ToolName;
use codex_tools::ToolSpec;
use codex_tools::WaitReason;
use codex_tools::WaitReminder;
use serde::Deserialize;

use super::super::shell_spec::create_write_stdin_tool;
use super::post_unified_exec_tool_use_payload;

#[derive(Debug, Deserialize)]
struct WriteStdinArgs {
    reason: Option<String>,
    #[serde(default)]
    chars: String,
    #[serde(default = "super::default_write_stdin_yield_time_ms")]
    yield_time_ms: u64,
    #[serde(default)]
    max_output_tokens: Option<usize>,
}

impl WriteStdinArgs {
    fn parse(payload: &ToolPayload) -> Result<Self, FunctionCallError> {
        let ToolPayload::Function { arguments } = payload else {
            return Err(FunctionCallError::RespondToModel(
                "write_stdin handler received unsupported payload".to_string(),
            ));
        };
        parse_arguments(arguments)
    }
}

pub struct WriteStdinHandler {
    bounds: BackgroundTerminalTimeoutBounds,
}

impl WriteStdinHandler {
    pub(crate) fn new(bounds: BackgroundTerminalTimeoutBounds) -> Self {
        Self { bounds }
    }
}

impl ToolExecutor<ToolInvocation> for WriteStdinHandler {
    fn tool_name(&self) -> ToolName {
        ToolName::plain("write_stdin")
    }

    fn spec(&self) -> ToolSpec {
        create_write_stdin_tool(self.bounds)
    }

    fn supports_parallel_tool_calls(&self) -> bool {
        true
    }

    fn handle(&self, invocation: ToolInvocation) -> codex_tools::ToolExecutorFuture<'_> {
        Box::pin(self.handle_call(invocation))
    }
}

impl WriteStdinHandler {
    async fn handle_call(
        &self,
        invocation: ToolInvocation,
    ) -> Result<Box<dyn crate::tools::context::ToolOutput>, FunctionCallError> {
        let ToolInvocation {
            session,
            turn,
            step_context,
            cancellation_token,
            call_id,
            payload,
            environments,
            source,
            ..
        } = invocation;

        let ToolEnvironments::Terminal(terminal) = environments else {
            return Err(FunctionCallError::Fatal(
                "write_stdin requires a terminal session".to_string(),
            ));
        };
        let args = WriteStdinArgs::parse(&payload)?;
        let reason = if args.chars.is_empty() {
            let reason = args.reason.as_deref().ok_or_else(|| {
                FunctionCallError::RespondToModel(
                    "reason is required when polling without input".to_string(),
                )
            })?;
            Some(WaitReason::new(reason).map_err(FunctionCallError::RespondToModel)?)
        } else {
            None
        };
        let preempt = step_context.preempt.clone();
        let started = std::time::Instant::now();
        let context = UnifiedExecContext::new(
            session.clone(),
            step_context,
            cancellation_token,
            call_id.into(),
        );
        let result = session
            .services
            .unified_exec_manager
            .write_stdin(
                &context,
                WriteStdinRequest {
                    terminal: &terminal,
                    input: &args.chars,
                    yield_time_ms: args.yield_time_ms,
                    max_output_tokens: args.max_output_tokens,
                    truncation_policy: context
                        .step_context
                        .settings
                        .model_info
                        .truncation_policy
                        .into(),
                    interaction_event: Some(WriteStdinInteractionEvent {
                        session: &session,
                        turn: &turn,
                    }),
                },
            )
            .await;
        let mut response = match result {
            Ok(response) => response,
            Err(UnifiedExecError::Cancelled) => {
                let secs = started.elapsed().as_secs_f32().max(0.1);
                return Ok(boxed_tool_output(AbortedToolOutput::user(secs)));
            }
            Err(err) => {
                let message = match err {
                    UnifiedExecError::StdinApproval(ToolError::Rejected(reason)) => {
                        format!("write_stdin rejected: {reason}")
                    }
                    UnifiedExecError::StdinApproval(ToolError::Codex(err)) => {
                        format!("write_stdin approval failed: {err}")
                    }
                    err => format!("write_stdin failed: {err}"),
                };
                return Err(FunctionCallError::RespondToModel(message));
            }
        };

        if response.process_id.is_none()
            && let crate::tools::context::ToolCallSource::CodeMode { cell_id, .. } = source
            && matches!(
                codex_protocol::openai_models::NativeRuntime::for_model(&turn.model_info().slug),
                Some((codex_protocol::openai_models::NativeRuntime::Agy, _))
            )
        {
            session
                .external_runtime
                .agy_terminal_waits
                .observe_exit(&response.event_call_id, cell_id);
        }
        if let Some(reason) = reason {
            let outcome = if response.process_id.is_some()
                && preempt.as_ref().is_some_and(|token| token.is_cancelled())
            {
                WaitReminder::Interrupted
            } else {
                WaitReminder::Returned
            };
            response.wait_reminder = Some(reason.reminder("write_stdin", outcome));
        }
        Ok(boxed_tool_output(response))
    }
}

impl CoreToolRuntime for WriteStdinHandler {
    fn live_environment_resolver(&self) -> Option<LiveEnvironmentResolver> {
        Some(super::terminal_session_for_input)
    }

    fn matches_kind(&self, payload: &ToolPayload) -> bool {
        matches!(payload, ToolPayload::Function { .. })
    }

    fn pre_tool_use_payload(&self, _invocation: &ToolInvocation) -> Option<PreToolUsePayload> {
        // `write_stdin` is transport for an existing exec session. Empty writes
        // are background polls, and non-empty writes continue a command that
        // already ran PreToolUse as Bash, so do not emit a second pre hook here.
        None
    }

    fn post_tool_use_payload(
        &self,
        invocation: &ToolInvocation,
        result: &dyn crate::tools::context::ToolOutput,
    ) -> Option<PostToolUsePayload> {
        // A `write_stdin` poll can observe final completion for the original
        // `exec_command`; emit that command's matching Bash PostToolUse.
        post_unified_exec_tool_use_payload(invocation, result)
    }
}
