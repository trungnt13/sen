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
                        .memento_history_readable(invocation.session.thread_id())
                        .await;
                    if crate::external_runtime::is_native_model(
                        &invocation.step_context.settings.model_info.slug,
                    ) {
                        if !matches!(readable, Ok(true)) {
                            return Err(FunctionCallError::RespondToModel(
                                "Local history unavailable; keeping current window.".into(),
                            ));
                        }
                        let turn = &invocation.step_context.turn;
                        let window = invocation.session.current_window().await.2;
                        if !turn
                            .extension_data
                            .get::<crate::session::context_window::MementoCheckpoint>()
                            .is_some_and(|checkpoint| checkpoint.window_id == window)
                        {
                            return Err(FunctionCallError::RespondToModel(
                                "Save a nonempty checkpoint in your own notes with memo.write_file, then call new_context again. The current window was kept.".into(),
                            ));
                        }
                        "Reset queued. End this response now with no more tools. SEN will resume the task in a fresh window."
                    } else if matches!(readable, Ok(true)) {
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
