use crate::function_tool::FunctionCallError;
use crate::session::token_budget::ContextWindowAction;
use crate::tools::context::FunctionToolOutput;
use crate::tools::context::ToolInvocation;
use crate::tools::context::ToolPayload;
use crate::tools::context::boxed_tool_output;
use crate::tools::registry::CoreToolRuntime;
use crate::tools::registry::ToolExecutor;
use codex_protocol::openai_models::ToolMessage;
use codex_tools::ToolName;
use codex_tools::ToolSpec;

pub struct NewContextWindowHandler {
    spec: ToolSpec,
}

impl NewContextWindowHandler {
    pub(crate) fn new(action: ContextWindowAction, messages: Option<&ToolMessage>) -> Self {
        Self {
            spec: super::new_context_window_spec::create_new_context_window_tool(action, messages),
        }
    }
}

impl ToolExecutor<ToolInvocation> for NewContextWindowHandler {
    fn tool_name(&self) -> ToolName {
        ToolName::plain(self.spec.name())
    }

    fn spec(&self) -> ToolSpec {
        self.spec.clone()
    }

    fn handle(&self, invocation: ToolInvocation) -> codex_tools::ToolExecutorFuture<'_> {
        Box::pin(async move {
            if !matches!(invocation.payload, ToolPayload::Function { .. }) {
                return Err(FunctionCallError::RespondToModel(format!(
                    "{} handler received unsupported payload",
                    self.spec.name()
                )));
            }

            if !invocation.session.allows_auto_compaction() {
                return Err(FunctionCallError::RespondToModel(
                    "Context changes are disabled for this thread.".to_string(),
                ));
            }

            let message = match invocation
                .step_context
                .turn
                .context_window_action(&invocation.step_context.settings.model_info)
            {
                ContextWindowAction::ResetWithNotes => {
                    let Some(store) = invocation
                        .session
                        .services
                        .thread_store
                        .as_any()
                        .downcast_ref::<codex_thread_store::LocalThreadStore>()
                    else {
                        return Err(FunctionCallError::RespondToModel(
                            "Local history unavailable; keeping current window.".into(),
                        ));
                    };
                    let readable = store
                        .scan_memento_history(
                            invocation.session.thread_id(),
                            /*output*/ false,
                            |seen, record| {
                                if matches!(
                                    record,
                                    codex_thread_store::MementoHistoryRecord::Item { .. }
                                ) {
                                    *seen = true;
                                }
                            },
                        )
                        .await;
                    if matches!(readable, Ok(true)) {
                        "A new context window will start without summarizing conversation history."
                    } else {
                        invocation
                            .session
                            .services
                            .thread_extension_data
                            .remove::<crate::HistoryNotesAvailable>();
                        "Local history unavailable. Requested summary compaction instead."
                    }
                }
                ContextWindowAction::Summarize => "Context compaction requested to keep a summary.",
            };
            invocation
                .session
                .request_new_context_window(&invocation.step_context.turn)
                .await;
            Ok(boxed_tool_output(FunctionToolOutput::from_text(
                message.to_string(),
                Some(true),
            )))
        })
    }
}

impl CoreToolRuntime for NewContextWindowHandler {}
