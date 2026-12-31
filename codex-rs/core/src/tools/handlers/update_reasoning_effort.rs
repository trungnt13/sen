use std::collections::BTreeMap;

use crate::function_tool::FunctionCallError::RespondToModel;
use crate::session::EffortChoices;
use crate::tools::context::ToolInvocation;
use crate::tools::context::ToolPayload;
use crate::tools::context::boxed_tool_output;
use crate::tools::handlers::parse_arguments;
use crate::tools::registry::CoreToolRuntime;
use crate::tools::registry::ToolExecutor;
use codex_protocol::openai_models::ReasoningEffort;
use codex_tools::JsonSchema;
use codex_tools::JsonToolOutput;
use codex_tools::ResponsesApiTool;
use codex_tools::ToolExecutorFuture;
use codex_tools::ToolName;
use codex_tools::ToolSpec;
use serde::Deserialize;
use serde_json::json;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateReasoningEffortArgs {
    effort: ReasoningEffort,
}

pub(in crate::tools) struct UpdateReasoningEffort(ToolSpec);

impl UpdateReasoningEffort {
    pub(in crate::tools) const NAME: &str = "update_reasoning_effort";

    pub(in crate::tools) fn new(EffortChoices(choices): &EffortChoices) -> Self {
        let (lowest, highest) = (&choices[0], &choices[choices.len() - 1]);
        Self(ToolSpec::Function(ResponsesApiTool {
            name: Self::NAME.into(),
            description: format!(
                "Stuck, failed assumptions or surprising results → raise effort. Several approaches failed → {highest}. Path clear → {lowest}, which returns control to System1. Applies from your next response and resets at turn end. Combine with other work in the same cell. Returns the effort now set."
            ),
            strict: false,
            defer_loading: None,
            parameters: JsonSchema::object(
                BTreeMap::from([(
                    "effort".into(),
                    JsonSchema::string_enum(
                        choices.iter().map(|effort| json!(effort)).collect(),
                        /*description*/ None,
                    ),
                )]),
                /*required*/ Some(vec!["effort".into()]),
                /*additional_properties*/ Some(false.into()),
            ),
            output_schema: Some(json!({"type": "string"}).into()),
        }))
    }
}

impl ToolExecutor<ToolInvocation> for UpdateReasoningEffort {
    fn tool_name(&self) -> ToolName {
        ToolName::plain(Self::NAME)
    }

    fn spec(&self) -> ToolSpec {
        self.0.clone()
    }

    fn supports_parallel_tool_calls(&self) -> bool {
        true
    }

    fn handle(&self, invocation: ToolInvocation) -> ToolExecutorFuture<'_> {
        Box::pin(async move {
            let ToolPayload::Function { arguments } = &invocation.payload else {
                return Err(RespondToModel("Expected function arguments.".into()));
            };
            let UpdateReasoningEffortArgs { effort } = parse_arguments(arguments)?;
            let applied = invocation
                .session
                .set_effort_minimum(&invocation.step_context, effort)
                .ok_or_else(|| RespondToModel("That effort is not available.".into()))?;
            Ok(boxed_tool_output(JsonToolOutput::new(json!(applied))))
        })
    }
}

impl CoreToolRuntime for UpdateReasoningEffort {}
