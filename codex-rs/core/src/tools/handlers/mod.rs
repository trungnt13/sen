pub(crate) mod apply_patch;
pub(crate) mod apply_patch_spec;
mod config;
mod current_time;
mod dynamic;
mod environment_info;
pub(crate) mod extension_tools;
pub(crate) mod get_additional_context;
mod get_context_remaining;
pub(crate) mod get_context_remaining_spec;
pub(crate) mod list_agent_models;
mod list_available_plugins_to_install;
pub(crate) mod list_available_plugins_to_install_spec;
mod mcp;
mod mcp_resource;
pub(crate) mod mcp_resource_spec;
pub(crate) mod multi_agents_common;
pub(crate) mod multi_agents_spec;
pub(crate) mod multi_agents_v2;
mod new_context_window;
pub(crate) mod new_context_window_spec;
mod plan;
pub(crate) mod plan_spec;
mod request_plugin_install;
pub(crate) mod request_plugin_install_spec;
mod request_user_input;
mod request_user_input_async;
pub(crate) mod request_user_input_spec;
mod send_message_to_user_async;
pub(crate) mod shell_spec;
mod sleep;
mod test_sync;
pub(crate) mod test_sync_spec;
mod tool_search;
pub(crate) mod tool_search_spec;
mod tui_wait;
pub(crate) mod unified_exec;
mod view_image;
pub(crate) mod view_image_spec;
mod wait_for_environment;

use crate::tools::context::ToolEnvironments;
use crate::tools::context::ToolInvocation;
use crate::tools::context::ToolPayload;
use serde::Deserialize;

use crate::function_tool::FunctionCallError;
use crate::session::step_context::StepContext;
use crate::session::turn_context::TurnEnvironment;
pub(crate) use crate::tools::code_mode::CodeModeExecuteHandler;
pub(crate) use crate::tools::code_mode::CodeModeWaitHandler;
pub use apply_patch::ApplyPatchHandler;
pub(crate) use config::ConfigTool;
pub use current_time::CurrentTimeHandler;
pub use dynamic::DynamicToolHandler;
pub(crate) use environment_info::ENVIRONMENT_INFO_TOOL_NAME;
pub(crate) use environment_info::EnvironmentInfoHandler;
pub use get_context_remaining::GetContextRemainingHandler;
pub use list_available_plugins_to_install::ListAvailablePluginsToInstallHandler;
pub use mcp::McpHandler;
pub(crate) use mcp::McpHandlerDefinition;
pub use mcp_resource::ListMcpResourceTemplatesHandler;
pub use mcp_resource::ListMcpResourcesHandler;
pub use mcp_resource::ReadMcpResourceHandler;
pub use new_context_window::NewContextWindowHandler;
pub use plan::PlanHandler;
pub use request_plugin_install::RequestPluginInstallHandler;
pub use request_user_input::RequestUserInputHandler;
pub use request_user_input_async::RequestUserInputAsyncHandler;
pub use send_message_to_user_async::SendMessageToUserAsyncHandler;
pub use sleep::SleepHandler;
pub use test_sync::TestSyncHandler;
pub(crate) use tool_search::ToolSearchHandler;
pub(crate) use tool_search::ToolSearchHandlerCache;
pub use unified_exec::ExecCommandHandler;
pub(crate) use unified_exec::ExecCommandHandlerOptions;
pub use unified_exec::WriteStdinHandler;
pub use view_image::ViewImageHandler;
pub(crate) use wait_for_environment::WAIT_FOR_ENVIRONMENT_TOOL_NAME;
pub(crate) use wait_for_environment::WaitForEnvironmentHandler;
pub use wait_for_environment::WaitForEnvironmentToolConfig;

/// The canonical namespaces for request tools that previously used plain function names.
pub(crate) fn request_tool_namespace(name: &str) -> Option<&'static str> {
    match name {
        request_user_input_spec::REQUEST_USER_INPUT_TOOL_NAME
        | request_user_input_spec::REQUEST_USER_INPUT_ASYNC_TOOL_NAME
        | request_user_input_spec::SEND_MESSAGE_TO_USER_ASYNC_TOOL_NAME => {
            Some(request_user_input_spec::MESSAGE_USER_NAMESPACE)
        }
        _ => None,
    }
}

pub(crate) fn parse_arguments<T>(arguments: &str) -> Result<T, FunctionCallError>
where
    T: for<'de> Deserialize<'de>,
{
    serde_json::from_str(arguments).map_err(|err| {
        FunctionCallError::RespondToModel(format!("failed to parse function arguments: {err}"))
    })
}

pub(super) const LEGACY_ENVIRONMENT_ID_DESCRIPTION: &str =
    "Environment id from <environment_context>. Omit to use the primary environment.";
pub(super) const ENVIRONMENT_ID_DESCRIPTION: &str =
    "ID from <environment_context>. Required when more than one environment is attached.";

#[derive(Deserialize)]
struct ToolEnvironmentArgs {
    environment_id: Option<String>,
}

fn function_tool_environment<T: serde::de::DeserializeOwned>(
    invocation: &ToolInvocation,
    environment_id: impl FnOnce(T) -> Option<String>,
) -> Result<ToolEnvironments, FunctionCallError> {
    let ToolPayload::Function { arguments } = &invocation.payload else {
        return Err(FunctionCallError::Fatal(
            "expected function arguments for environment selection".to_string(),
        ));
    };
    let environment_id = environment_id(parse_arguments(arguments)?);
    let env = invocation
        .step_context
        .resolve_env(environment_id.as_deref())?;
    Ok(ToolEnvironments::single_executor(env))
}

pub(crate) fn selected_executor<'a>(
    environments: &'a ToolEnvironments,
    step: &'a StepContext,
) -> Result<&'a TurnEnvironment, FunctionCallError> {
    match environments {
        ToolEnvironments::Arguments(args) if let [(_, env)] = args.as_slice() => Ok(env),
        // Direct handler callers may supply only the step context.
        ToolEnvironments::All => Ok(step.resolve_env(/*target*/ None)?),
        _ => Err(FunctionCallError::Fatal(
            "expected one executor for this call".to_string(),
        )),
    }
}

impl From<crate::environment_selection::ResolveEnvError> for FunctionCallError {
    fn from(error: crate::environment_selection::ResolveEnvError) -> Self {
        Self::RespondToModel(error.to_string())
    }
}
