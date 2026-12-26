use crate::context::ContextualUserFragment;
use crate::function_tool::FunctionCallError;
use crate::tools::context::FunctionToolOutput;
use crate::tools::context::ToolInvocation;
use crate::tools::context::ToolOutput;
use crate::tools::context::ToolPayload;
use crate::tools::context::boxed_tool_output;
use crate::tools::handlers::get_context_remaining_spec::GET_CONTEXT_REMAINING_TOOL_NAME;
use crate::tools::registry::CoreToolRuntime;
use crate::tools::registry::ToolExecutor;
use codex_code_mode::CodeModeToolResult;
use codex_protocol::models::ContentItem;
use codex_protocol::models::ResponseInputItem;
use codex_protocol::openai_models::NativeRuntime;
use codex_protocol::openai_models::ToolMessage;
use codex_tools::ToolName;
use codex_tools::ToolSpec;
use serde_json::json;

#[derive(Debug, Clone)]
struct GetContextRemainingOutput {
    tokens_left: Option<i64>,
    native: bool,
}

impl GetContextRemainingOutput {
    fn fragment(&self) -> ContentItem {
        if self.native {
            let text = match self.tokens_left {
                Some(tokens_left) => format!(
                    "Estimated headroom against the native or configured reference window: {tokens_left} tokens at the latest reported request."
                ),
                None => "Native context usage or capacity is unavailable.".to_owned(),
            };
            return ContentItem::InputText { text };
        }
        match self.tokens_left {
            Some(tokens_left) => {
                crate::context::TokenBudgetRemainingContext::new(tokens_left).render()
            }
            None => crate::context::TokenBudgetRemainingContext::unknown().render(),
        }
    }
}

impl ToolOutput for GetContextRemainingOutput {
    fn log_output(&self) -> String {
        self.fragment().into_text().unwrap_or_default()
    }

    fn success_for_logging(&self) -> bool {
        true
    }

    fn to_response_item(&self, call_id: &str, payload: &ToolPayload) -> ResponseInputItem {
        FunctionToolOutput::from_content(vec![self.fragment().into()], Some(true))
            .to_response_item(call_id, payload)
    }

    fn code_mode_result(&self, _payload: &ToolPayload) -> CodeModeToolResult {
        CodeModeToolResult::from(json!({
            "tokens_left": self.tokens_left,
        }))
    }
}

pub struct GetContextRemainingHandler {
    spec: ToolSpec,
}

impl GetContextRemainingHandler {
    pub(crate) fn new(messages: Option<&ToolMessage>, model: &str) -> Self {
        let mut spec =
            super::get_context_remaining_spec::create_get_context_remaining_tool(messages);
        if crate::external_runtime::is_native_model(model)
            && let ToolSpec::Function(tool) = &mut spec
        {
            tool.description = "Estimated headroom: Claude capacity or configured Cursor/AGY reference minus latest reported request input. Null until known; not a compaction threshold or spending limit.".into();
        }
        Self { spec }
    }
}

impl ToolExecutor<ToolInvocation> for GetContextRemainingHandler {
    fn tool_name(&self) -> ToolName {
        ToolName::plain(GET_CONTEXT_REMAINING_TOOL_NAME)
    }

    fn supports_parallel_tool_calls(&self) -> bool {
        true
    }

    fn spec(&self) -> ToolSpec {
        self.spec.clone()
    }

    fn handle(&self, invocation: ToolInvocation) -> codex_tools::ToolExecutorFuture<'_> {
        Box::pin(async move {
            if !matches!(invocation.payload, ToolPayload::Function { .. }) {
                return Err(FunctionCallError::RespondToModel(
                    "get_context_remaining handler received unsupported payload".to_string(),
                ));
            }

            let session = invocation.session.as_ref();
            let turn = invocation.step_context.turn.as_ref();
            let model = invocation.step_context.settings.model_info.slug.as_str();
            let runtime = NativeRuntime::for_model(model).map(|(runtime, _)| runtime);
            let tokens_left = if let Some(runtime) = runtime {
                session
                    .native_context_tokens_remaining(turn, runtime, model)
                    .await
            } else {
                crate::session::context_window::context_window_token_status(
                    session,
                    turn,
                    &invocation.step_context.settings.model_info,
                    invocation.step_context.token_budget.as_ref(),
                )
                .await
                .base_window_tokens_remaining
            };

            Ok(boxed_tool_output(GetContextRemainingOutput {
                tokens_left,
                native: runtime.is_some(),
            }))
        })
    }
}

impl CoreToolRuntime for GetContextRemainingHandler {}
