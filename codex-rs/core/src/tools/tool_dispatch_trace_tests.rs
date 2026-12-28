use std::sync::Arc;

use tokio_util::sync::CancellationToken;

use crate::function_tool::FunctionCallError;
use crate::session::session::Session;
use crate::session::step_context::StepContext;
use crate::session::tests::make_session_and_context;
use crate::session::turn_context::TurnContext;
use crate::tools::code_mode::CodeModeService;
use crate::tools::code_mode::CodeModeWaitHandler;
use crate::tools::code_mode::WAIT_TOOL_NAME;
use crate::tools::context::FunctionToolOutput;
use crate::tools::context::ToolCallSource;
use crate::tools::context::ToolInvocation;
use crate::tools::context::ToolPayload;
use crate::tools::registry::CoreToolRuntime;
use crate::tools::registry::ToolExecutor;
use crate::tools::registry::ToolRegistry;
use crate::turn_diff_tracker::TurnDiffTracker;

struct TestHandler {
    tool_name: codex_tools::ToolName,
}

impl ToolExecutor<ToolInvocation> for TestHandler {
    fn tool_name(&self) -> codex_tools::ToolName {
        self.tool_name.clone()
    }

    fn spec(&self) -> codex_tools::ToolSpec {
        codex_tools::ToolSpec::Function(codex_tools::ResponsesApiTool {
            name: self.tool_name.name.clone(),
            description: "Test tool.".to_string(),
            strict: false,
            defer_loading: None,
            parameters: codex_tools::JsonSchema::default(),
            output_schema: None,
        })
    }

    fn handle(&self, _invocation: ToolInvocation) -> codex_tools::ToolExecutorFuture<'_> {
        Box::pin(async {
            Ok(
                Box::new(FunctionToolOutput::from_text("ok".to_string(), Some(true)))
                    as Box<dyn crate::tools::context::ToolOutput>,
            )
        })
    }
}

impl CoreToolRuntime for TestHandler {}

struct WaitTestSessionProvider;

impl codex_code_mode::CodeModeSessionProvider for WaitTestSessionProvider {
    fn create_session(&self) -> codex_code_mode::CodeModeSessionProviderFuture<'_> {
        Box::pin(async {
            Ok(Arc::new(WaitTestSession) as Arc<dyn codex_code_mode::CodeModeSession>)
        })
    }
}

struct WaitTestSession;

impl codex_code_mode::CodeModeSession for WaitTestSession {
    fn execute<'a>(
        &'a self,
        _request: codex_code_mode::ExecuteRequest,
        _delegate: Arc<dyn codex_code_mode::CodeModeSessionDelegate>,
        _preempt: Option<CancellationToken>,
    ) -> codex_code_mode::CodeModeSessionResultFuture<'a, codex_code_mode::StartedCell> {
        Box::pin(async { Err("test session cannot execute cells".to_string()) })
    }

    fn wait<'a>(
        &'a self,
        request: codex_code_mode::WaitRequest,
        _preempt: Option<CancellationToken>,
    ) -> codex_code_mode::CodeModeSessionResultFuture<'a, codex_code_mode::WaitOutcome> {
        if request.cell_id.as_str() == "live" {
            return Box::pin(async move {
                Ok(codex_code_mode::WaitOutcome::LiveCell(
                    codex_code_mode::RuntimeResponse::Yielded {
                        timer_elapsed: false,
                        cell_id: request.cell_id,
                        content_items: Vec::new(),
                        code_mode_host_duration: None,
                    },
                ))
            });
        }
        self.terminate(request.cell_id.into())
    }

    fn terminate<'a>(
        &'a self,
        request: codex_code_mode::TerminateRequest,
    ) -> codex_code_mode::CodeModeSessionResultFuture<'a, codex_code_mode::WaitOutcome> {
        Box::pin(async move {
            let cell_id = request.cell_id;
            Ok(codex_code_mode::WaitOutcome::MissingCell(
                codex_code_mode::RuntimeResponse::Result {
                    code_mode_host_duration: None,
                    result_buffered_for: std::time::Duration::ZERO,
                    error_text: Some(format!("exec cell {cell_id} not found")),
                    cell_id,
                    content_items: Vec::new(),
                },
            ))
        })
    }

    fn shutdown<'a>(&'a self) -> codex_code_mode::CodeModeSessionResultFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }
}

#[tokio::test]
async fn dispatch_accepts_calls_from_model_and_code_mode() -> anyhow::Result<()> {
    let (session, turn) = make_session_and_context().await;
    let registry = ToolRegistry::with_handler_for_test(Arc::new(TestHandler {
        tool_name: codex_tools::ToolName::plain("test_tool"),
    }));
    let session = Arc::new(session);
    let turn = Arc::new(turn);

    registry
        .dispatch_any_with_state(
            test_invocation(
                Arc::clone(&session),
                Arc::clone(&turn),
                "direct-call",
                "test_tool",
                ToolCallSource::Direct,
                "{}",
            ),
            /*call_state*/ None,
        )
        .await?;
    registry
        .dispatch_any_with_state(
            test_invocation(
                session,
                turn,
                "code-mode-call",
                "test_tool",
                ToolCallSource::CodeMode {
                    cell_id: "cell-1".to_string(),
                    runtime_tool_call_id: "tool-1".to_string(),
                },
                "{}",
            ),
            /*call_state*/ None,
        )
        .await?;

    Ok(())
}

#[tokio::test]
async fn dispatch_reports_unsupported_tool_to_model() {
    let (session, turn) = make_session_and_context().await;

    let registry = ToolRegistry::empty_for_test();
    let session = Arc::new(session);
    let turn = Arc::new(turn);

    let result = registry
        .dispatch_any_with_state(
            test_invocation(
                session,
                turn,
                "unsupported-call",
                "missing_tool",
                ToolCallSource::Direct,
                "{}",
            ),
            /*call_state*/ None,
        )
        .await;

    assert!(matches!(result, Err(FunctionCallError::RespondToModel(_))));
}

#[tokio::test]
async fn dispatch_rejects_incompatible_payload() {
    let (session, turn) = make_session_and_context().await;

    let registry = ToolRegistry::with_handler_for_test(Arc::new(TestHandler {
        tool_name: codex_tools::ToolName::plain(codex_code_mode::PUBLIC_TOOL_NAME),
    }));
    let session = Arc::new(session);
    let turn = Arc::new(turn);

    let result = registry
        .dispatch_any_with_state(
            test_invocation_with_payload(
                session,
                turn,
                "incompatible-call",
                codex_tools::ToolName::plain(codex_code_mode::PUBLIC_TOOL_NAME),
                ToolCallSource::Direct,
                ToolPayload::Custom {
                    input: "{}".to_string(),
                },
            ),
            /*call_state*/ None,
        )
        .await;

    assert!(matches!(result, Err(FunctionCallError::Fatal(_))));
}

#[tokio::test]
async fn wait_handler_rejects_invalid_cell_id() -> anyhow::Result<()> {
    let (mut session, turn) = make_session_and_context().await;
    session.services.code_mode_service = CodeModeService::new(
        session.thread_id,
        Arc::new(WaitTestSessionProvider),
        &turn.config.code_mode,
        session.services.executed_tool_calls.clone(),
    );

    let registry = ToolRegistry::with_handler_for_test(Arc::new(CodeModeWaitHandler::new(
        codex_code_mode::DEFAULT_MAX_OUTPUT_TOKENS_PER_EXEC_CALL,
        turn.config.code_mode.default_exec_yield_time_ms,
        /*description_override*/ None,
        /*parameters_override*/ None,
    )));
    let session = Arc::new(session);
    let turn = Arc::new(turn);

    let dispatch = |call_id, arguments| {
        let mut invocation = test_invocation(
            Arc::clone(&session),
            Arc::clone(&turn),
            call_id,
            WAIT_TOOL_NAME,
            ToolCallSource::Direct,
            arguments,
        );
        invocation.tool_name = invocation.tool_name.with_default_namespace();
        registry.dispatch_any_with_state(invocation, /*call_state*/ None)
    };
    dispatch(
        "live-wait",
        r#"{"reason":"Collect cell result","cell_id":"live"}"#,
    )
    .await?;
    dispatch(
        "missing-wait",
        r#"{"reason":"Collect cell result","cell_id":"noop","terminate":true}"#,
    )
    .await?;
    assert!(matches!(
        dispatch(
            "invalid-wait",
            r#"{"reason":"Collect cell result","cell_id":5}"#
        )
        .await,
        Err(FunctionCallError::RespondToModel(_))
    ));

    Ok(())
}

fn test_invocation(
    session: Arc<Session>,
    turn: Arc<TurnContext>,
    call_id: &str,
    tool_name: &str,
    source: ToolCallSource,
    arguments: &str,
) -> ToolInvocation {
    test_invocation_with_payload(
        session,
        turn,
        call_id,
        codex_tools::ToolName::plain(tool_name),
        source,
        ToolPayload::Function {
            arguments: arguments.to_string(),
        },
    )
}

fn test_invocation_with_payload(
    session: Arc<Session>,
    turn: Arc<TurnContext>,
    call_id: &str,
    tool_name: codex_tools::ToolName,
    source: ToolCallSource,
    payload: ToolPayload,
) -> ToolInvocation {
    let step_context = StepContext::for_test(Arc::clone(&turn));
    ToolInvocation {
        session,
        step_context,
        cancellation_token: CancellationToken::new(),
        tracker: Arc::new(tokio::sync::Mutex::new(TurnDiffTracker::new())),
        call_id: call_id.into(),
        tool_name,
        source,
        payload,
        native_call: None,
        environments: Default::default(),
    }
}
