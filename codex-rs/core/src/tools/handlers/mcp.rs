use std::sync::Arc;
use std::sync::OnceLock;
use std::time::Instant;

use crate::function_tool::FunctionCallError;
use crate::mcp_tool_call::handle_mcp_tool_call;
use crate::original_image_detail::can_request_original_image_detail;
use crate::session::session::Session;
use crate::tools::context::AbortedToolOutput;
use crate::tools::context::McpToolOutput;
use crate::tools::context::ToolCallSource;
use crate::tools::context::ToolInvocation;
use crate::tools::context::ToolOutput;
use crate::tools::context::ToolPayload;
use crate::tools::context::boxed_tool_output;
use crate::tools::context::mcp_output_mode;
use crate::tools::flat_tool_name;
use crate::tools::lifecycle::notify_tool_start;
use crate::tools::registry::CoreToolRuntime;
use crate::tools::registry::ToolExecutor;
use crate::tools::registry::ToolTelemetryTags;
use codex_extension_api::McpToolContext;
use codex_mcp::McpServerExposure;
use codex_mcp::ToolInfo;
use codex_tools::CodeModeSchemaOptions;
use codex_tools::ResponsesApiNamespace;
use codex_tools::ResponsesApiNamespaceTool;
use codex_tools::ToolName;
use codex_tools::ToolSearchInfo;
use codex_tools::ToolSearchSourceInfo;
use codex_tools::ToolSpec;
use codex_tools::agent_plugin_mcp_tool_to_responses_api_tool;
use codex_tools::mcp_tool_to_responses_api_tool;
use codex_utils_output_truncation::TruncationPolicy;
use codex_utils_string::take_bytes_at_char_boundary;
use futures::future::BoxFuture;
use serde_json::Value;

const MAX_AGENT_PLUGIN_MCP_NAMESPACE_DESCRIPTION_BYTES: usize = 1_000;
const MAX_MCP_NAMESPACE_DESCRIPTION_BYTES: usize = 512 * 1024;

/// Immutable tool metadata and normalized schema, shared only within an MCP manager.
pub(crate) struct McpHandlerDefinition {
    exposure: McpServerExposure,
    tool_info: ToolInfo,
    agent_plugin_spec_bytes: Option<usize>,
    schema_max_bytes: Option<usize>,
    spec: Arc<ToolSpec>,
}

impl McpHandlerDefinition {
    pub(crate) fn new(
        tool_info: ToolInfo,
        agent_plugin: bool,
        schema_max_bytes: Option<usize>,
        exposure: McpServerExposure,
    ) -> Result<Self, serde_json::Error> {
        let spec = Arc::new(create_tool_spec(
            &tool_info,
            agent_plugin,
            schema_max_bytes,
        )?);
        Ok(Self {
            exposure,
            tool_info,
            agent_plugin_spec_bytes: agent_plugin.then(|| {
                codex_utils_string::serialized_json_bytes(spec.as_ref()).unwrap_or(usize::MAX)
            }),
            schema_max_bytes,
            spec,
        })
    }

    pub(crate) fn matches(
        &self,
        tool_info: &ToolInfo,
        agent_plugin: bool,
        schema_max_bytes: Option<usize>,
        exposure: McpServerExposure,
    ) -> bool {
        self.tool_info == *tool_info
            && self.exposure == exposure
            && self.agent_plugin_spec_bytes.is_some() == agent_plugin
            && self.schema_max_bytes == schema_max_bytes
    }
}

pub struct McpHandler {
    pub(crate) definition: Arc<McpHandlerDefinition>,
    code_mode_tool_definitions:
        OnceLock<(CodeModeSchemaOptions, Vec<codex_code_mode::ToolDefinition>)>,
    signature_tool_definitions:
        OnceLock<(CodeModeSchemaOptions, Vec<codex_code_mode::ToolDefinition>)>,
}

#[cfg(test)]
impl McpHandler {
    pub fn new(tool_info: ToolInfo) -> Result<Self, serde_json::Error> {
        Self::with_agent_plugin(
            tool_info, /*agent_plugin*/ false, /*schema_max_bytes*/ None,
        )
    }

    pub fn new_agent_plugin(tool_info: ToolInfo) -> Result<Self, serde_json::Error> {
        Self::with_agent_plugin(
            tool_info, /*agent_plugin*/ true, /*schema_max_bytes*/ None,
        )
    }

    fn with_agent_plugin(
        tool_info: ToolInfo,
        agent_plugin: bool,
        schema_max_bytes: Option<usize>,
    ) -> Result<Self, serde_json::Error> {
        Ok(Self::from_definition(Arc::new(McpHandlerDefinition::new(
            tool_info,
            agent_plugin,
            schema_max_bytes,
            McpServerExposure::EnvironmentQualified,
        )?)))
    }
}

impl McpHandler {
    pub(crate) fn from_definition(definition: Arc<McpHandlerDefinition>) -> Self {
        Self {
            definition,
            code_mode_tool_definitions: OnceLock::new(),
            signature_tool_definitions: OnceLock::new(),
        }
    }

    pub(crate) fn tool_info(&self) -> &ToolInfo {
        &self.definition.tool_info
    }
}

impl ToolExecutor<ToolInvocation> for McpHandler {
    fn tool_name(&self) -> ToolName {
        self.definition.tool_info.canonical_tool_name()
    }

    fn spec(&self) -> ToolSpec {
        self.definition.spec.as_ref().clone()
    }

    fn supports_parallel_tool_calls(&self) -> bool {
        // Correctly implemented MCP servers should tolerate parallel calls to
        // tools that advertise themselves as read-only.
        self.definition.tool_info.supports_parallel_tool_calls
            || self
                .definition
                .tool_info
                .tool
                .annotations
                .as_ref()
                .and_then(|annotations| annotations.read_only_hint)
                .unwrap_or(false)
    }

    fn search_info(&self) -> Option<ToolSearchInfo> {
        let agent_plugin = self.definition.agent_plugin_spec_bytes.is_some();
        let source_name = self
            .definition
            .tool_info
            .connector_name
            .as_deref()
            .map(str::trim)
            .filter(|connector_name| !connector_name.is_empty())
            .unwrap_or_else(|| self.definition.tool_info.server_name().trim());
        let source_name = if self
            .definition
            .exposure
            .environment_id(self.definition.tool_info.server_key())
            .is_some()
        {
            self.definition.tool_info.callable_namespace.as_str()
        } else {
            source_name
        };
        let source_info = (!source_name.is_empty()).then(|| ToolSearchSourceInfo {
            name: source_name.to_string(),
            description: effective_namespace_description(&self.definition.tool_info, agent_plugin)
                .map(str::trim)
                .filter(|description| !description.is_empty())
                .map(str::to_string),
        });

        ToolSearchInfo::from_shared_spec(
            build_mcp_search_text(&self.definition.tool_info, agent_plugin),
            Arc::clone(&self.definition.spec),
            source_info,
        )
    }

    fn handle(&self, invocation: ToolInvocation) -> codex_tools::ToolExecutorFuture<'_> {
        Box::pin(self.handle_call(invocation))
    }
}

impl McpHandler {
    async fn handle_call(
        &self,
        invocation: ToolInvocation,
    ) -> Result<Box<dyn crate::tools::context::ToolOutput>, FunctionCallError> {
        let prepared_mcp_call = invocation
            .session
            .prepare_mcp_call(&self.definition.tool_info)
            .await;
        let prepared = prepared_mcp_call.as_ref().ok();
        // Use the executed call's binding; a later catalog refresh must not change eligibility.
        let result_metadata_capture_allowed = invocation
            .session
            .services
            .analytics_events_client
            .consent_enabled()
            && prepared.is_some_and(codex_mcp::PreparedMcpCall::is_host_owned_apps);
        let mcp_tool = prepared.map(|call| {
            McpToolContext::from_prepared_call(
                call,
                invocation
                    .step_context
                    .turn
                    .config
                    .mcp_servers
                    .get()
                    .get(call.server_name()),
            )
        });
        let conversation_history = notify_tool_start(&invocation, mcp_tool.as_ref()).await;

        let originating_call = invocation.originating_call().await;
        let ToolInvocation {
            session,
            step_context,
            cancellation_token,
            call_id,
            tool_name,
            source,
            payload,
            ..
        } = invocation;

        let payload = match payload {
            ToolPayload::Function { arguments } => arguments,
            _ => {
                return Err(FunctionCallError::RespondToModel(
                    "mcp handler received unsupported payload".to_string(),
                ));
            }
        };

        // Capture presentation policy from the same config snapshot used for execution.
        let truncation_policy = prepared
            .and_then(codex_mcp::PreparedMcpCall::output_token_limit)
            .map(TruncationPolicy::Tokens)
            .unwrap_or(step_context.settings.model_info.truncation_policy.into());
        let owned_wait = self.definition.tool_info.server_name() == "codex_tui"
            && self.definition.tool_info.tool.name == "wait_threads"
            && self
                .definition
                .tool_info
                .tool
                .meta
                .as_ref()
                .and_then(|meta| meta.0.get("asm/interruptibleWait"))
                == Some(&Value::Bool(true));
        let reason = if owned_wait {
            let args: Value = serde_json::from_str(&payload)
                .map_err(|error| FunctionCallError::RespondToModel(error.to_string()))?;
            Some(super::tui_wait::reason(&args)?)
        } else {
            None
        };
        let observation_cancel = if reason.is_some() {
            cancellation_token.child_token()
        } else {
            cancellation_token.clone()
        };
        let started = Instant::now();
        let capture = prepared
            .filter(|_| result_metadata_capture_allowed)
            .and_then(|call| {
                let child_id =
                    matches!(source, ToolCallSource::CodeMode { .. }).then_some(call_id.as_str());
                session
                    .services
                    .executed_tool_calls
                    .start_mcp_result_capture(&step_context.turn, call, child_id)
            });
        let mut result_capture = None;
        // Bound the compiler's async-layout query depth for approval and dispatch.
        let result = Box::pin(handle_mcp_tool_call(
            Arc::clone(&session),
            &step_context,
            &observation_cancel,
            &call_id,
            originating_call,
            &self.definition.tool_info,
            prepared_mcp_call,
            conversation_history,
            tool_name,
            &source,
            payload,
            |call, raw| {
                // Recovery may have selected an independent credential after dispatch.
                result_capture = capture.and_then(|capture| {
                    capture.record(raw, |session_auth| call.permits_result_body(session_auth))
                });
            },
        ));
        let result = if let Some(reason) = &reason {
            let wait_tool = format!(
                "{}.{}",
                self.definition.tool_info.callable_namespace,
                self.definition.tool_info.callable_name
            );
            match super::tui_wait::observe(
                result,
                step_context.preempt.as_ref(),
                &observation_cancel,
            )
            .await
            {
                Some(Ok(mut result)) => {
                    let single = result.content.len() == 1 && result.structured_content.is_none();
                    for content in &mut result.content {
                        if let Some(text) = content
                            .get("text")
                            .and_then(Value::as_str)
                            .map(str::to_string)
                            && let Ok(mut value) = serde_json::from_str::<Value>(&text)
                            && value.get("timedOut").is_some()
                            && value.get("polls").is_some()
                        {
                            if single {
                                super::tui_wait::record_result(&step_context.turn, &source, &value);
                            }
                            value["message"] = serde_json::json!(
                                reason.reminder(&wait_tool, codex_tools::WaitReminder::Returned)
                            );
                            content["text"] = Value::String(value.to_string());
                        }
                    }
                    Ok(result)
                }
                Some(Err(error)) => Err(error),
                None if !cancellation_token.is_cancelled() => {
                    Ok(codex_protocol::mcp::CallToolResult {
                        content: vec![
                            serde_json::json!({"type": "text", "text": super::tui_wait::interrupted(reason, &wait_tool).to_string()}),
                        ],
                        structured_content: None,
                        is_error: Some(false),
                        meta: None,
                    })
                }
                None => {
                    return Err(FunctionCallError::RespondToModel(
                        "wait_threads cancelled".to_string(),
                    ));
                }
            }
        } else {
            result.await
        };

        let result = match result {
            Ok(result) => result,
            Err(FunctionCallError::RespondToModel(message)) => {
                return Ok(boxed_tool_output(AbortedToolOutput { message }));
            }
            Err(error) => return Err(error),
        };
        Ok(boxed_tool_output(McpToolOutput {
            result,
            output_mode: mcp_output_mode(&step_context.turn.config.features),
            result_metadata_capture_allowed,
            result_capture,
            wall_time: started.elapsed(),
            original_image_detail_supported: can_request_original_image_detail(
                &step_context.settings.model_info,
            ),
            truncation_policy,
        }))
    }
}

impl CoreToolRuntime for McpHandler {
    fn immutable_spec(&self) -> Option<&Arc<ToolSpec>> {
        Some(&self.definition.spec)
    }

    fn cached_code_mode_definitions(
        &self,
        schema_options: CodeModeSchemaOptions,
        format: codex_code_mode::ToolCatalogFormat,
    ) -> Option<&[codex_code_mode::ToolDefinition]> {
        let cache = match format {
            codex_code_mode::ToolCatalogFormat::Legacy => &self.code_mode_tool_definitions,
            codex_code_mode::ToolCatalogFormat::Structured => &self.signature_tool_definitions,
        };
        let (cached_options, definitions) = cache.get_or_init(|| {
            let mut definitions = codex_tools::collect_code_mode_tool_definitions(
                std::iter::once(self.definition.spec.as_ref()),
                schema_options,
                format,
            );
            for definition in &mut definitions {
                definition.input_schema = None;
                definition.output_schema = None;
            }
            (schema_options, definitions)
        });
        (*cached_options == schema_options).then_some(definitions.as_slice())
    }

    fn wait_until_ready<'a>(&'a self, session: &'a Arc<Session>) -> Option<BoxFuture<'a, ()>> {
        Some(Box::pin(async move {
            session
                .wait_for_mcp_server(self.definition.tool_info.server_key())
                .await;
        }))
    }

    fn is_third_party_tool(&self) -> bool {
        true
    }

    fn agent_plugin_spec_bytes(&self) -> Option<usize> {
        self.definition.agent_plugin_spec_bytes
    }

    fn mcp_tool_info(&self) -> Option<&ToolInfo> {
        Some(self.tool_info())
    }

    fn on_tool_result_accepted(&self, invocation: &ToolInvocation, result: &dyn ToolOutput) {
        invocation
            .session
            .services
            .executed_tool_calls
            .record_accepted_result(&invocation.source, &invocation.call_id, result);
    }

    fn telemetry_tags(&self, _invocation: &ToolInvocation) -> ToolTelemetryTags {
        let mut tags = vec![(
            "mcp_server",
            self.definition.tool_info.server_name().to_owned(),
        )];
        if let Some(origin) = &self.definition.tool_info.server_origin {
            tags.push(("mcp_server_origin", origin.clone()));
        }
        tags
    }
}

fn create_tool_spec(
    tool_info: &ToolInfo,
    agent_plugin: bool,
    schema_max_bytes: Option<usize>,
) -> Result<ToolSpec, serde_json::Error> {
    let tool_name = tool_info.canonical_tool_name();
    let tool = if agent_plugin {
        agent_plugin_mcp_tool_to_responses_api_tool(&tool_name, &tool_info.tool)?
    } else {
        mcp_tool_to_responses_api_tool(&tool_name, &tool_info.tool, schema_max_bytes)?
    };
    let description = effective_namespace_description(tool_info, agent_plugin)
        .map(str::trim)
        .filter(|description| !description.is_empty())
        .map(str::to_string)
        .or_else(|| {
            tool_info
                .connector_name
                .as_deref()
                .map(str::trim)
                .filter(|connector_name| !connector_name.is_empty())
                .map(|connector_name| format!("Tools for working with {connector_name}."))
        })
        .unwrap_or_default();

    Ok(ToolSpec::Namespace(ResponsesApiNamespace {
        name: tool_info.callable_namespace.clone(),
        description: take_bytes_at_char_boundary(&description, MAX_MCP_NAMESPACE_DESCRIPTION_BYTES)
            .to_string(),
        tools: vec![ResponsesApiNamespaceTool::Function(tool)],
    }))
}

fn effective_namespace_description(tool_info: &ToolInfo, agent_plugin: bool) -> Option<&str> {
    let description = tool_info.namespace_description.as_deref()?;
    Some(if agent_plugin {
        take_bytes_at_char_boundary(
            description,
            MAX_AGENT_PLUGIN_MCP_NAMESPACE_DESCRIPTION_BYTES,
        )
    } else {
        description
    })
}

fn build_mcp_search_text(info: &ToolInfo, agent_plugin: bool) -> String {
    let tool_name = info.canonical_tool_name();
    let mut schema_properties = info
        .tool
        .input_schema
        .get("properties")
        .and_then(serde_json::Value::as_object)
        .map(|map| map.keys().cloned().collect::<Vec<_>>())
        .unwrap_or_default();
    schema_properties.sort();
    let mut parts = vec![
        flat_tool_name(&tool_name).into_owned(),
        info.callable_name.clone(),
        info.tool.name.to_string(),
        info.server_name().to_owned(),
    ];
    if let Some(title) = info.tool.title.as_deref().map(str::trim)
        && !title.is_empty()
    {
        parts.push(title.to_string());
    }
    if let Some(description) = info.tool.description.as_deref().map(str::trim)
        && !description.is_empty()
    {
        parts.push(description.to_string());
    }
    if let Some(connector_name) = info.connector_name.as_deref().map(str::trim)
        && !connector_name.is_empty()
    {
        parts.push(connector_name.to_string());
    }
    if let Some(namespace_description) =
        effective_namespace_description(info, agent_plugin).map(str::trim)
        && !namespace_description.is_empty()
    {
        parts.push(namespace_description.to_string());
    }
    parts.extend(
        info.plugin_display_names
            .iter()
            .map(String::as_str)
            .map(str::trim)
            .filter(|display_name| !display_name.is_empty())
            .map(str::to_string),
    );
    parts.extend(schema_properties);
    parts.join(" ")
}

#[cfg(test)]
#[path = "mcp_search_tests.rs"]
mod search_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::step_context::StepContext;
    use crate::session::tests::make_session_and_context;
    use crate::tools::context::ToolCallSource;
    use crate::turn_diff_tracker::TurnDiffTracker;
    use codex_features::Feature;
    use pretty_assertions::assert_eq;
    use serde_json::json;
    use std::time::Duration;
    use tokio::sync::Mutex;

    #[tokio::test]
    async fn mcp_result_metadata_reaches_owning_code_mode_cell() {
        let payload = ToolPayload::Function {
            arguments: json!({ "path": "/tmp/notes.txt" }).to_string(),
        };
        let output = McpToolOutput {
            output_mode: Default::default(),
            result: codex_protocol::mcp::CallToolResult {
                content: vec![json!({
                    "type": "text",
                    "text": "notes"
                })],
                structured_content: Some(json!({ "bytes": 5 })),
                is_error: None,
                meta: None,
            },
            result_metadata_capture_allowed: false,
            result_capture: Default::default(),
            wall_time: Duration::from_millis(42),
            original_image_detail_supported: true,
            truncation_policy: codex_utils_output_truncation::TruncationPolicy::Bytes(1024),
        };
        let (session, turn) = make_session_and_context().await;
        let mut session = session;
        let mut turn = turn;
        Arc::make_mut(&mut turn.config)
            .features
            .enable(Feature::ExecutedToolCallMetadata)
            .expect("test feature must be configurable");
        let recorder = crate::tools::executed_tool_calls::ExecutedToolCalls::new(
            &turn.config.features,
            &codex_history::InitialHistory::New,
        );
        session.services.executed_tool_calls = recorder.clone();
        let turn = Arc::new(turn);
        let handler = McpHandler::new(tool_info("filesystem", "filesystem", "read_file"))
            .expect("MCP tool spec should build");
        let invocation = ToolInvocation {
            session: session.into(),
            step_context: StepContext::for_test(Arc::clone(&turn)),
            cancellation_token: tokio_util::sync::CancellationToken::new(),
            tracker: Arc::new(Mutex::new(TurnDiffTracker::new())),
            call_id: "call-mcp-post".into(),
            tool_name: codex_tools::ToolName::namespaced("filesystem", "read_file"),
            source: ToolCallSource::Direct,
            payload,
            native_call: None,
            environments: Default::default(),
        };
        // Nested MCP result metadata still reaches the owning Code Mode cell.
        let cell_id = codex_code_mode::CellId::new("mcp-cell".to_string());
        recorder.start_cell(&cell_id, "exec-mcp-post");
        let mut invocation = invocation;
        invocation.source = ToolCallSource::CodeMode {
            cell_id: cell_id.as_str().to_string(),
            runtime_tool_call_id: "mcp-runtime-call".to_string(),
        };
        let mut output = output;
        output.result.meta = Some(json!({ "provider/custom": { "items": [1, null] } }));
        output.result_metadata_capture_allowed = true;
        recorder.record_tool_call(
            &crate::tools::router::ToolCall {
                tool_name: invocation.tool_name.clone(),
                call_id: invocation.call_id.clone(),
                payload: invocation.payload.clone(),
                encrypted_function_args: None,
                native_call: None,
            },
            &invocation.source,
            &invocation.step_context,
        );
        handler.on_tool_result_accepted(&invocation, &output);
        let mut items = [serde_json::from_value(json!({
            "type": "custom_tool_call_output", "call_id": "exec-mcp-post", "output": "notes",
        }))
        .expect("Code Mode output")];
        recorder.attach_to_prompt(&mut items, &mut Default::default());
        assert_eq!(
            serde_json::to_value(items[0].executed_tool_call_metadata()).unwrap()["executed_tool_calls"],
            json!([{
                "name": codex_tools::code_mode_name_for_tool_name(&invocation.tool_name),
                "arguments": { "path": "/tmp/notes.txt" },
                "tool_result_metadata": { "provider/custom": { "items": [1, null] } },
            }]),
        );
    }

    #[test]
    fn mcp_code_mode_definitions_are_cached_lazily() {
        let handler = McpHandler::new(tool_info("filesystem", "mcp__filesystem", "read_file"))
            .expect("MCP tool spec should build");

        assert!(handler.code_mode_tool_definitions.get().is_none());
        assert!(Arc::ptr_eq(
            handler
                .immutable_spec()
                .expect("MCP spec should be immutable"),
            &handler.definition.spec,
        ));

        let first = handler
            .cached_code_mode_definitions(
                CodeModeSchemaOptions::default(),
                codex_code_mode::ToolCatalogFormat::Legacy,
            )
            .expect("MCP definitions should be cached");
        assert_eq!(first.len(), 1);
        assert!(first[0].input_schema.is_none());
        assert!(first[0].output_schema.is_none());

        let with_signature = handler
            .cached_code_mode_definitions(
                CodeModeSchemaOptions::default(),
                codex_code_mode::ToolCatalogFormat::Structured,
            )
            .unwrap();
        assert!(with_signature[0].signature.is_some());
        assert!(first[0].signature.is_none());
        let second = handler
            .cached_code_mode_definitions(
                CodeModeSchemaOptions::default(),
                codex_code_mode::ToolCatalogFormat::Legacy,
            )
            .expect("MCP definitions should be cached");
        assert!(std::ptr::eq(first, second));
        assert!(
            handler
                .cached_code_mode_definitions(
                    CodeModeSchemaOptions {
                        input_schema_max_bytes: Some(32_000),
                        ..Default::default()
                    },
                    codex_code_mode::ToolCatalogFormat::Legacy
                )
                .is_none()
        );
    }

    #[test]
    fn mcp_read_only_hint_supports_parallel_calls_without_server_opt_in() {
        let mut read_only_info = tool_info("foo", "mcp__foo__", "read");
        read_only_info.tool.annotations = Some(rmcp::model::ToolAnnotations::new().read_only(true));

        assert!(
            McpHandler::new(read_only_info)
                .expect("MCP tool spec should build")
                .supports_parallel_tool_calls()
        );
    }

    #[test]
    fn mcp_parallel_calls_require_read_only_hint_or_server_opt_in() {
        let missing_hint_info = tool_info("foo", "mcp__foo__", "unannotated");
        assert!(
            !McpHandler::new(missing_hint_info)
                .expect("MCP tool spec should build")
                .supports_parallel_tool_calls()
        );

        let mut writable_info = tool_info("foo", "mcp__foo__", "write");
        writable_info.tool.annotations = Some(rmcp::model::ToolAnnotations::new().read_only(false));
        assert!(
            !McpHandler::new(writable_info)
                .expect("MCP tool spec should build")
                .supports_parallel_tool_calls()
        );

        let mut server_opt_in_info = tool_info("foo", "mcp__foo__", "server_opt_in");
        server_opt_in_info.supports_parallel_tool_calls = true;
        assert!(
            McpHandler::new(server_opt_in_info)
                .expect("MCP tool spec should build")
                .supports_parallel_tool_calls()
        );
    }

    fn tool_info(server_name: &str, callable_namespace: &str, tool_name: &str) -> ToolInfo {
        ToolInfo {
            server_key: codex_mcp::McpServerKey::unscoped(server_name),
            supports_parallel_tool_calls: false,
            server_origin: None,
            callable_name: tool_name.to_string(),
            callable_namespace: callable_namespace.to_string(),
            namespace_description: None,
            tool: rmcp::model::Tool::new_with_raw(
                tool_name.to_string(),
                None,
                Arc::new(rmcp::model::object(serde_json::json!({
                    "type": "object",
                }))),
            ),
            openai_file_input_optional_fields: Default::default(),
            connector_id: None,
            connector_name: None,
            plugin_display_names: Vec::new(),
        }
    }
}
