use std::collections::BTreeMap;
use std::fmt::Write;

use crate::function_tool::FunctionCallError::RespondToModel;
use crate::tools::context::ToolCallSource;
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
use serde_json::Value;
use serde_json::json;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateReasoningEffortArgs {
    effort: ReasoningEffort,
}

pub(in crate::tools) struct UpdateReasoningEffort(ToolSpec);

impl UpdateReasoningEffort {
    pub(in crate::tools) const NAME: &str = "update_reasoning_effort";

    pub(in crate::tools) fn new(rubric: String, choices: Vec<(String, String)>) -> Self {
        let mut description = format!(
            "Actively manage your reasoning effort throughout the task. Reassess before substantive investigation, implementation, and verification. Raise effort when assumptions fail or difficult judgment remains. Lower it when the approach is settled. Combine adjustments with useful work in the same Code Mode cell. Changes apply to the next response. Avoid standalone calls solely to lower effort; the baseline is restored at turn end. The latest <reasoning_effort> message gives task_baseline_effort and last_effort, the effort of this response.\n\n{rubric}\n\nAvailable efforts:"
        );
        let efforts: Vec<_> = choices
            .into_iter()
            .map(|(effort, guidance)| {
                write!(description, "\n- {effort}: {guidance}").expect("write to string");
                Value::String(effort)
            })
            .collect();
        Self(ToolSpec::Function(ResponsesApiTool {
            name: Self::NAME.into(),
            description,
            strict: false,
            defer_loading: None,
            parameters: JsonSchema::object(
                BTreeMap::from([(
                    "effort".into(),
                    JsonSchema::string_enum(efforts.clone(), /*description*/ None),
                )]),
                /*required*/ Some(vec!["effort".into()]),
                /*additional_properties*/ Some(false.into()),
            ),
            output_schema: Some(json!({"type": "string", "enum": efforts}).into()),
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
            if !matches!(invocation.source, ToolCallSource::CodeMode { .. }) {
                return Err(RespondToModel(
                    "Use tools.update_reasoning_effort inside Code Mode.".into(),
                ));
            }
            let ToolPayload::Function { arguments } = &invocation.payload else {
                return Err(RespondToModel("Expected function arguments.".into()));
            };
            let UpdateReasoningEffortArgs { effort } = parse_arguments(arguments)?;
            let accepted = json!(effort.as_str());
            if !invocation
                .session
                .update_reasoning_effort(&invocation.step_context, effort)
                .await
            {
                return Err(RespondToModel(
                    "Reasoning effort not changed: the choice is unavailable or the request is stale."
                        .into(),
                ));
            }
            Ok(boxed_tool_output(JsonToolOutput::new(accepted)))
        })
    }
}

impl CoreToolRuntime for UpdateReasoningEffort {}
