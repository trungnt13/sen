use crate::function_tool::FunctionCallError;
use crate::session::StandaloneCompaction;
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
    pub(crate) fn new(messages: Option<&ToolMessage>) -> Self {
        Self {
            spec: super::new_context_window_spec::create_new_context_window_tool(messages),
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

            let turn = &invocation.step_context.turn;
            if turn.extension_data.get::<StandaloneCompaction>().is_some() {
                return Err(FunctionCallError::RespondToModel(
                    "SEN opens the fresh window after your reply. Save your note, then end your reply.".to_string(),
                ));
            }
            let status = invocation.session.note_status().await;
            if turn.local_notes_available(&invocation.step_context.settings.model_info)
                && status.needs_save()
            {
                return Err(FunctionCallError::RespondToModel(format!(
                    "Context was not reset. {} Then call new_context as the next action.",
                    status.describe()
                )));
            }

            let message = if crate::external_runtime::is_native_model(
                &invocation.step_context.settings.model_info.slug,
            ) {
                "Reset queued. End this response now with no more tools. SEN will resume the task in a fresh window."
            } else {
                "A new context window will start without summarizing conversation history."
            };
            invocation
                .session
                .request_new_context_window(
                    &invocation.step_context.turn,
                    codex_history::ContextTransitionActor::Agent,
                )
                .await;
            Ok(boxed_tool_output(FunctionToolOutput::from_text(
                message.to_string(),
                Some(true),
            )))
        })
    }
}

impl CoreToolRuntime for NewContextWindowHandler {}
