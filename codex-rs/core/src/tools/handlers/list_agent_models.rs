//! Exposes current spawn choices without embedding them in the tool schema.

use super::multi_agents_common::function_arguments;
use super::multi_agents_spec::spawn_agent_models_description;
use super::parse_arguments;
use crate::agent::model_catalog::SubagentCatalogUse;
use crate::agent::model_catalog::turn_model_catalog;
use crate::session::session::Session;
use crate::session::turn_context::TurnContext;
use crate::tools::context::FunctionToolOutput;
use crate::tools::context::ToolInvocation;
use crate::tools::context::boxed_tool_output;
use crate::tools::registry::CoreToolRuntime;
use crate::tools::registry::ToolExecutor;
use codex_models_manager::manager::RefreshStrategy;
use codex_tools::JsonSchema;
use codex_tools::ResponsesApiTool;
use codex_tools::ToolName;
use codex_tools::ToolSpec;
use std::collections::BTreeMap;

pub(crate) const LIST_AGENT_MODELS_TOOL_NAME: &str = "list_agent_models";

pub(crate) struct ListAgentModelsHandler;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ListAgentModelsArgs {}

impl ToolExecutor<ToolInvocation> for ListAgentModelsHandler {
    fn tool_name(&self) -> ToolName {
        ToolName::plain(LIST_AGENT_MODELS_TOOL_NAME)
    }

    fn supports_parallel_tool_calls(&self) -> bool {
        true
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec::Function(ResponsesApiTool {
            name: self.tool_name().name,
            description: "List currently available spawn_agent models, descriptions, supported reasoning efforts, defaults, and any selectable service tiers. No arguments.".to_string(),
            strict: false,
            defer_loading: None,
            parameters: JsonSchema::object(BTreeMap::new(), /*required*/ None, Some(false.into())),
            output_schema: None,
        })
    }

    fn handle(&self, invocation: ToolInvocation) -> codex_tools::ToolExecutorFuture<'_> {
        Box::pin(async move {
            let _: ListAgentModelsArgs = parse_arguments(&function_arguments(invocation.payload)?)?;
            let listing = agent_model_listing(
                &invocation.session,
                &invocation.step_context.turn,
                &invocation.step_context.settings.model_info.slug,
                RefreshStrategy::Offline,
            )
            .await;
            Ok(boxed_tool_output(FunctionToolOutput::from_text(
                listing,
                Some(true),
            )))
        })
    }
}

impl CoreToolRuntime for ListAgentModelsHandler {}

pub(crate) async fn agent_model_listing(
    session: &Session,
    turn: &TurnContext,
    parent_model: &str,
    refresh: RefreshStrategy,
) -> String {
    let manager = &session.services.inference().catalog;
    let active_models = manager
        .raw_model_catalog(refresh, turn.config.http_client_factory())
        .await
        .models;
    let base_manager = session
        .services
        .local_agent_runtime
        .subagent_base_models_manager(&turn.config, session)
        .await;
    let base_catalog = match base_manager.as_deref() {
        // As with the static catalog, do not refresh another provider's credentials.
        Some(manager) => Some((manager, manager.get_remote_models().await)),
        None => None,
    };
    let (mut models, details) = turn_model_catalog(
        manager.as_ref(),
        active_models,
        base_catalog,
        &turn.config,
        parent_model,
        turn.multi_agent_version,
        SubagentCatalogUse::Lookup,
    );
    for model in &mut models {
        model.service_tiers.retain(|tier| {
            turn.config.multi_agent_v2.expose_spawn_agent_service_tier
                && turn.config.features.service_tier_enabled(&tier.id)
        });
    }
    let heading = if turn.config.multi_agent_v2.requires_spawn_agent_model() {
        "Available model overrides"
    } else {
        "Available model overrides (optional; inherited parent model is preferred)"
    };
    spawn_agent_models_description(
        &models,
        turn.multi_agent_version,
        turn.config.multi_agent_v2.subagent_model_list.as_deref(),
        &details,
        heading,
        /*include_service_tiers*/ true,
    )
}
