//! Applies captured Multi-Agent V2 catalog overrides and namespaces to tool specifications.
//! Parameter schemas drop encryption annotations; execution is unchanged.

use crate::session::session::Session;
use crate::tools::context::ToolInvocation;
use crate::tools::handlers::multi_agents_spec::require_spawn_agent_fork_turns;
use crate::tools::handlers::multi_agents_spec::require_spawn_agent_model;
use crate::tools::registry::CoreToolRuntime;
use codex_tools::JsonSchema;
use codex_tools::ResponsesApiNamespace;
use codex_tools::ResponsesApiNamespaceTool;
use codex_tools::ToolExecutor;
use codex_tools::ToolExposure;
use codex_tools::ToolName;
use codex_tools::ToolSpec;
use futures::future::BoxFuture;
use std::sync::Arc;

/// Shared namespace description for native tools and host extensions.
pub const MULTI_AGENT_V2_NAMESPACE_DESCRIPTION: &str =
    "Tools for spawning and managing sub-agents.";

pub(crate) fn multi_agent_v2_handler(
    handler: impl CoreToolRuntime + 'static,
    namespace: Option<&str>,
    description_override: Option<&str>,
    parameters_override: Option<&str>,
) -> Arc<dyn CoreToolRuntime> {
    let parameters_override = parameters_override.map(|parameters| -> Result<JsonSchema, &str> {
        let mut parameters = codex_tools::parse_catalog_tool_parameters(parameters)?;
        // SEN delivers inter-agent messages as plaintext, so catalog markers must not
        // make the server encrypt arguments.
        for property in parameters
            .properties
            .iter_mut()
            .flat_map(|properties| Arc::make_mut(properties).values_mut())
        {
            property.encrypted = None;
        }
        Ok(parameters)
    });
    if let Some(Err(reason)) = &parameters_override {
        tracing::warn!(tool = %handler.tool_name(), reason, "Invalid catalog tool parameters; using bundled parameters");
    }
    let parameters_override = parameters_override.and_then(Result::ok);
    if namespace.is_none() && description_override.is_none() && parameters_override.is_none() {
        return Arc::new(handler);
    }
    Arc::new(MultiAgentV2ToolOverrides {
        handler: Arc::new(handler),
        namespace: namespace.map(str::to_owned),
        description_override: description_override.map(str::to_owned),
        parameters_override,
    })
}

struct MultiAgentV2ToolOverrides {
    handler: Arc<dyn CoreToolRuntime>,
    namespace: Option<String>,
    description_override: Option<String>,
    parameters_override: Option<JsonSchema>,
}

impl ToolExecutor<ToolInvocation> for MultiAgentV2ToolOverrides {
    fn tool_name(&self) -> ToolName {
        let tool_name = self.handler.tool_name();
        match &self.namespace {
            Some(namespace) => ToolName::namespaced(namespace.clone(), tool_name.name),
            None => tool_name,
        }
    }

    fn spec(&self) -> ToolSpec {
        let mut spec = self.handler.spec();
        if let ToolSpec::Function(tool) = &mut spec {
            if let Some(description) = &self.description_override {
                tool.description.clone_from(description);
            }
            if let Some(parameters) = &self.parameters_override
                && (tool.name != "spawn_agent"
                    || (parameters.schema_ref.is_none()
                        && parameters.any_of.is_none()
                        && parameters.one_of.is_none()
                        && parameters.all_of.is_none()))
            {
                // A composed spawn schema could still impose conflicting requirements
                // after patching its root. Use the bundled schema for those overrides.
                let require_model = tool.name == "spawn_agent"
                    && tool
                        .parameters
                        .required
                        .as_deref()
                        .is_some_and(|required| required.iter().any(|name| name == "model"));
                let agent_type = tool
                    .parameters
                    .properties
                    .as_ref()
                    .and_then(|properties| properties.get("agent_type"))
                    .cloned();
                let service_tier = tool
                    .parameters
                    .properties
                    .as_ref()
                    .and_then(|properties| properties.get("service_tier"))
                    .cloned();
                let environment_ids = tool
                    .parameters
                    .properties
                    .as_ref()
                    .and_then(|properties| properties.get("environment_ids"))
                    .cloned();
                tool.parameters.clone_from(parameters);
                match tool.name.as_str() {
                    "spawn_agent" => {
                        require_spawn_agent_fork_turns(&mut tool.parameters);
                        if require_model {
                            require_spawn_agent_model(&mut tool.parameters);
                        }
                        let properties =
                            Arc::make_mut(tool.parameters.properties.get_or_insert_default());
                        if let Some(schema) = agent_type {
                            properties
                                .entry("agent_type".to_string())
                                .and_modify(|role| role.schema_type.clone_from(&schema.schema_type))
                                .or_insert(schema);
                        }
                        // Catalog overrides cannot enable the environment selector or require it.
                        if let Some(schema) = environment_ids {
                            properties.insert("environment_ids".to_string(), schema);
                        } else {
                            properties.remove("environment_ids");
                        }
                        if let Some(tier) = service_tier
                            && properties.contains_key("model")
                        {
                            properties.entry("service_tier".to_string()).or_insert(tier);
                        } else {
                            properties.remove("service_tier");
                        }
                        if let Some(required) = tool.parameters.required.take() {
                            let mut required = required.into_vec();
                            required
                                .retain(|name| name != "service_tier" && name != "environment_ids");
                            if !required.iter().any(|name| name == "agent_type") {
                                required.push("agent_type".to_string());
                            }
                            tool.parameters.required = Some(required.into_boxed_slice());
                        }
                    }
                    "wait_agent" => codex_tools::require_wait_reason(&mut tool.parameters),
                    _ => {}
                }
            }
        }
        match (&self.namespace, spec) {
            (Some(namespace), ToolSpec::Function(tool)) => {
                ToolSpec::Namespace(ResponsesApiNamespace {
                    name: namespace.clone(),
                    description: MULTI_AGENT_V2_NAMESPACE_DESCRIPTION.to_string(),
                    tools: vec![ResponsesApiNamespaceTool::Function(tool)],
                })
            }
            (_, spec) => spec,
        }
    }

    fn exposure(&self) -> ToolExposure {
        self.handler.exposure()
    }

    fn supports_parallel_tool_calls(&self) -> bool {
        self.handler.supports_parallel_tool_calls()
    }

    fn handle(&self, invocation: ToolInvocation) -> codex_tools::ToolExecutorFuture<'_> {
        self.handler.handle(invocation)
    }
}

impl CoreToolRuntime for MultiAgentV2ToolOverrides {
    fn wait_until_ready<'a>(&'a self, session: &'a Arc<Session>) -> Option<BoxFuture<'a, ()>> {
        self.handler.wait_until_ready(session)
    }

    fn matches_kind(&self, payload: &crate::tools::context::ToolPayload) -> bool {
        self.handler.matches_kind(payload)
    }

    fn create_diff_consumer(
        &self,
    ) -> Option<Box<dyn crate::tools::registry::ToolArgumentDiffConsumer>> {
        self.handler.create_diff_consumer()
    }
}
