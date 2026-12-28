use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;
use std::time::Instant;

use crate::function_tool::FunctionCallError;
use crate::function_tool::OrCancelToolExt;
use crate::memory_usage::emit_metric_for_tool_read;
use crate::memory_usage::shell_script_for_invocation;
use crate::session::session::Session;
use crate::session::step_context::StepContext;
use crate::tools::context::AbortedToolOutput;
use crate::tools::context::ToolCallState;
use crate::tools::context::ToolEnvironments;
use crate::tools::context::ToolInvocation;
use crate::tools::context::ToolOutput;
use crate::tools::context::ToolPayload;
use crate::tools::lifecycle::notify_tool_finish;
use crate::tools::lifecycle::notify_tool_start;
use crate::tools::router::tool_log_payload;
use crate::tools::tool_dispatch_trace::ToolDispatchTrace;
use crate::util::error_or_panic;
use codex_code_mode::CodeModeToolResult;
use codex_extension_api::ToolCallOutcome;
use codex_extension_api::ToolPolicy;
use codex_history::CodexHarnessMetadata;
use codex_history::ResponseItemEnvelope;
use codex_protocol::items::MemoActivity;
use codex_protocol::models::ResponseItem;
use codex_protocol::openai_models::ToolDescriptionPrefixes;
use codex_protocol::parse_command::ParsedCommand;
use codex_protocol::protocol::EventMsg;
use codex_rollout::state_db;
use codex_rollout_trace::ExecutionStatus;
use codex_shell_command::parse_command::parse_shell_script;
use codex_tool_call_id::ToolCallId;
use codex_tools::FunctionsNamespaceFunctionPrefixes;
use codex_tools::ToolName;
use codex_tools::ToolSearchInfo;
use codex_tools::ToolSpec;
use futures::future::BoxFuture;
use indexmap::IndexMap;
use indexmap::map::Entry;

pub(crate) type LiveEnvironmentResolver =
    fn(&ToolInvocation) -> BoxFuture<'_, Result<ToolEnvironments, FunctionCallError>>;

pub(crate) type ToolTelemetryTags = Vec<(&'static str, String)>;

pub use codex_tools::ToolExecutor;
pub use codex_tools::ToolExposure;

pub(crate) const RESERVED_EXTERNAL_TOOL_NAMES: &[&str] = &["exec_command", "shell_command"];

/// Typed runtime contract for locally executed tools.
///
/// Implementers provide the shared `ToolExecutor` behavior plus optional
/// core-owned metadata for telemetry, tool search, and argument diffs.
pub(crate) trait CoreToolRuntime: ToolExecutor<ToolInvocation> {
    /// The handler observes its cancellation token and must finish before dispatch is aborted.
    fn finishes_on_cancellation(&self) -> bool {
        false
    }

    /// Returns a shared spec when both the spec and search metadata are immutable.
    fn immutable_spec(&self) -> Option<&Arc<ToolSpec>> {
        None
    }

    /// Return a separate spec only when the JavaScript binding differs from the direct tool.
    fn code_mode_spec(&self) -> Option<ToolSpec> {
        None
    }

    /// Returns lazily cached, augmented Code Mode definitions owned by this runtime.
    /// Input and output schemas must be cleared after rendering their declarations.
    /// Return None when the requested schema options differ from the cached options.
    fn cached_code_mode_definitions(
        &self,
        _schema_options: codex_tools::CodeModeSchemaOptions,
        _catalog_format: codex_code_mode::ToolCatalogFormat,
    ) -> Option<&[codex_code_mode::ToolDefinition]> {
        None
    }

    /// Returns a readiness wait for this exact tool before taking the execution gate.
    fn wait_until_ready<'a>(&'a self, _session: &'a Arc<Session>) -> Option<BoxFuture<'a, ()>> {
        None
    }

    /// True for MCP/app and client-supplied dynamic tools.
    /// A built-in stays false even if a client's tool has the same name.
    fn is_third_party_tool(&self) -> bool {
        false
    }

    /// Identify the environments selected by the original input.
    fn environments_for_input(
        &self,
        _invocation: &ToolInvocation,
    ) -> Result<ToolEnvironments, FunctionCallError> {
        Ok(ToolEnvironments::All)
    }

    /// Select a shared resolver when the environment belongs to a live resource.
    fn live_environment_resolver(&self) -> Option<LiveEnvironmentResolver> {
        None
    }

    /// Original model declaration size, only for tools from portable plugins.
    fn agent_plugin_spec_bytes(&self) -> Option<usize> {
        None
    }

    /// Returns the MCP tool advertised by this runtime.
    fn mcp_tool_info(&self) -> Option<&codex_mcp::ToolInfo> {
        None
    }

    /// Returns the owning server only for MCP-backed tool runtimes.
    fn mcp_server_name(&self) -> Option<&str> {
        self.mcp_tool_info().map(codex_mcp::ToolInfo::server_name)
    }

    fn matches_kind(&self, payload: &ToolPayload) -> bool {
        matches!(
            payload,
            ToolPayload::Function { .. } | ToolPayload::ToolSearch { .. }
        )
    }

    fn telemetry_tags(&self, _invocation: &ToolInvocation) -> ToolTelemetryTags {
        Vec::new()
    }

    /// Observes an accepted tool result.
    fn on_tool_result_accepted(&self, _invocation: &ToolInvocation, _result: &dyn ToolOutput) {}

    /// Creates an optional consumer for streamed tool argument diffs.
    fn create_diff_consumer(&self) -> Option<Box<dyn ToolArgumentDiffConsumer>> {
        None
    }
}

/// Consumes streamed argument diffs for a tool call and emits protocol events
/// derived from partial tool input.
pub(crate) trait ToolArgumentDiffConsumer: Send {
    /// Consume the next argument diff for a tool call.
    fn consume_diff(&mut self, step: &StepContext, call_id: String, diff: &str)
    -> Option<EventMsg>;

    /// Finish consuming argument diffs before the tool call completes.
    fn finish(&mut self) -> Result<Option<EventMsg>, FunctionCallError> {
        Ok(None)
    }
}

pub(crate) struct AnyToolResult {
    pub(crate) call_id: ToolCallId,
    pub(crate) payload: ToolPayload,
    pub(crate) result: Box<dyn ToolOutput>,
}

impl AnyToolResult {
    pub(crate) fn into_response(self, file_backed_tool_audio: bool) -> ResponseItemEnvelope {
        let Self {
            call_id,
            payload,
            mut result,
            ..
        } = self;
        let memo = result.memo_record().map(Box::new);
        let memo_receipts = result.take_memo_receipts();
        let memento_only_observation = result.memento_only_observation();
        let observed_memo_save = result.observed_memo_save().map(str::to_owned);
        let waited_exec = result.waited_exec().map(str::to_owned);
        let history_truncation_token_limit = result.fallback_token_limit_override();
        let item = result.to_response_item(&call_id, &payload).into();
        let producer_bounded_tool_audio = file_backed_tool_audio
            && result.output_budget_applied()
            && matches!(&item, ResponseItem::FunctionCallOutput { output, .. }
                 | ResponseItem::CustomToolCallOutput { output, .. } if output.contains_audio());
        ResponseItemEnvelope {
            item: item.into(),
            metadata: (memo.is_some()
                || !memo_receipts.is_empty()
                || memento_only_observation
                || waited_exec.is_some()
                || observed_memo_save.is_some()
                || producer_bounded_tool_audio
                || history_truncation_token_limit.is_some())
            .then_some(CodexHarnessMetadata {
                memo,
                memo_receipts,
                memento_only_observation,
                waited_exec,
                observed_memo_save,
                producer_bounded_tool_audio,
                history_truncation_token_limit,
                ..Default::default()
            }),
        }
    }

    pub(crate) fn code_mode_result(self) -> CodeModeToolResult {
        let Self {
            payload, result, ..
        } = self;
        result.into_code_mode_result(&payload)
    }
}

/// Captured with the tool plan.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum NativeReview {
    #[default]
    Disabled,
    Required,
}

/// A tool runtime together with its effective exposure and review policy for the current step.
pub(crate) struct RegisteredTool {
    pub(crate) runtime: Arc<dyn CoreToolRuntime>,
    pub(crate) exposure: ToolExposure,
    pub(crate) native_review: NativeReview,
    pub(super) is_trusted: bool,
    /// Per-step description override; never written back to a shared runtime.
    pub(crate) model_spec: Option<Arc<ToolSpec>>,
}

impl RegisteredTool {
    /// Nested ranking must not promote a Code Mode-only runtime to direct search.
    pub(super) fn available_in_direct_search(&self) -> bool {
        self.exposure.is_deferred() && self.runtime.exposure() != ToolExposure::CodeModeOnly
    }

    /// Direct declarations and Code Mode without an override use this spec.
    pub(crate) fn spec(&self) -> Arc<ToolSpec> {
        self.model_spec
            .as_ref()
            .or_else(|| self.runtime.immutable_spec())
            .cloned()
            .unwrap_or_else(|| Arc::new(self.runtime.spec()))
    }

    pub(crate) fn code_mode_spec_override(&self) -> Option<ToolSpec> {
        let mut spec = self.runtime.code_mode_spec()?;
        // Keep the same per-step description prefix on both declarations.
        if let Some(ToolSpec::Function(direct)) = self.model_spec.as_deref()
            && let ToolSpec::Function(nested) = &mut spec
        {
            nested.description.clone_from(&direct.description);
        }
        Some(spec)
    }

    /// Runtime caches describe the original spec, so cannot serve an overridden one.
    pub(crate) fn cached_runtime(&self) -> Option<&Arc<dyn CoreToolRuntime>> {
        (self.model_spec.is_none() && self.runtime.immutable_spec().is_some())
            .then_some(&self.runtime)
    }
}

#[derive(Default)]
pub struct ToolRegistry {
    tools: IndexMap<ToolName, RegisteredTool>,
    functions_namespace_function_prefixes: FunctionsNamespaceFunctionPrefixes,
    first_collision: Option<ToolName>,
    pub(crate) tool_policy: Arc<ToolPolicy>,
}

impl ToolRegistry {
    pub(crate) fn search_info(&self, tool: &RegisteredTool) -> Option<ToolSearchInfo> {
        let info = tool.runtime.search_info()?;
        // A runtime may advertise a different search schema or description. Preserve it,
        // along with its ranking text and source, rather than substituting the normal spec.
        match self
            .functions_namespace_function_prefixes
            .prepare(&tool.runtime.tool_name(), || {
                info.entry.to_loadable_spec().into()
            }) {
            Some(spec) => ToolSearchInfo::from_spec(info.entry.search_text, spec, info.source_info),
            None => Some(info),
        }
    }

    /// Prepare registered functions and the exec/wait wrappers added later in the plan.
    pub(crate) fn apply_functions_namespace_function_prefixes(
        &mut self,
        prefixes: Option<&ToolDescriptionPrefixes>,
    ) {
        let registered = self
            .tools
            .iter()
            .filter(|(_, tool)| tool.exposure != ToolExposure::Hidden)
            .map(|(name, _)| name.clone());
        let wrappers = [
            codex_code_mode::PUBLIC_TOOL_NAME,
            codex_code_mode::WAIT_TOOL_NAME,
        ]
        .into_iter()
        .map(ToolName::plain)
        .filter(|name| self.tool_policy.allows(name));
        let prefixes =
            FunctionsNamespaceFunctionPrefixes::new(prefixes, registered.chain(wrappers));
        for tool in self.tools.values_mut() {
            tool.model_spec = prefixes
                .prepare(&tool.runtime.tool_name(), || tool.runtime.spec())
                .map(Arc::new);
        }
        self.functions_namespace_function_prefixes = prefixes;
    }

    fn prepare_tool(
        &self,
        runtime: Arc<dyn CoreToolRuntime>,
        exposure: ToolExposure,
    ) -> RegisteredTool {
        let model_spec = self
            .functions_namespace_function_prefixes
            .prepare(&runtime.tool_name(), || runtime.spec())
            .map(Arc::new);
        RegisteredTool {
            runtime,
            exposure,
            native_review: NativeReview::Disabled,
            is_trusted: false,
            model_spec,
        }
    }

    pub(crate) fn with_tool_policy(tool_policy: Arc<ToolPolicy>) -> Self {
        Self {
            tool_policy,
            ..Self::default()
        }
    }

    #[cfg(test)]
    pub(crate) fn from_tools(tools: impl IntoIterator<Item = Arc<dyn CoreToolRuntime>>) -> Self {
        let mut registry = Self::default();

        for runtime in tools {
            registry.register_trusted(runtime);
        }

        registry
    }

    pub(crate) fn add<T>(&mut self, handler: T)
    where
        T: CoreToolRuntime + 'static,
    {
        self.register_trusted(Arc::new(handler));
    }

    pub(crate) fn add_with_exposure<T>(&mut self, handler: T, exposure: ToolExposure)
    where
        T: CoreToolRuntime + 'static,
    {
        self.register_trusted_with_exposure(Arc::new(handler), exposure);
    }

    pub(crate) fn register_trusted(&mut self, runtime: Arc<dyn CoreToolRuntime>) {
        let exposure = runtime.exposure();
        self.register_trusted_with_exposure(runtime, exposure);
    }

    pub(crate) fn register_trusted_with_exposure(
        &mut self,
        runtime: Arc<dyn CoreToolRuntime>,
        exposure: ToolExposure,
    ) {
        self.register_trusted_with_native_review(runtime, exposure, NativeReview::Disabled);
    }

    pub(crate) fn register_trusted_with_native_review(
        &mut self,
        runtime: Arc<dyn CoreToolRuntime>,
        exposure: ToolExposure,
        native_review: NativeReview,
    ) {
        let tool_name = runtime.tool_name().with_default_namespace();
        if !self.tool_policy.allows(&tool_name) {
            return;
        }
        let mut tool = self.prepare_tool(runtime, exposure);
        tool.native_review = native_review;
        tool.is_trusted = true;
        match self.tools.entry(tool_name) {
            Entry::Vacant(entry) => {
                entry.insert(tool);
            }
            Entry::Occupied(entry) => {
                let tool_name = entry.key();
                error_or_panic(format!("tool {tool_name} already registered"));
            }
        }
    }

    pub(crate) fn prepend_trusted(&mut self, runtime: Arc<dyn CoreToolRuntime>) {
        let tool_name = runtime.tool_name().with_default_namespace();
        if !self.tool_policy.allows(&tool_name) {
            return;
        }
        if self.tools.contains_key(&tool_name) {
            error_or_panic(format!("tool {tool_name} already registered"));
            return;
        }

        let exposure = runtime.exposure();
        let mut tool = self.prepare_tool(runtime, exposure);
        tool.is_trusted = true;
        self.tools.shift_insert(0, tool_name, tool);
    }

    pub(crate) fn register_external(&mut self, runtime: Arc<dyn CoreToolRuntime>) -> bool {
        let exposure = runtime.exposure();
        self.register_external_with_exposure(runtime, exposure)
    }

    pub(crate) fn register_external_with_exposure(
        &mut self,
        runtime: Arc<dyn CoreToolRuntime>,
        exposure: ToolExposure,
    ) -> bool {
        let tool_name = runtime.tool_name().with_default_namespace();
        if !self.tool_policy.allows(&tool_name) {
            return false;
        }
        if tool_name.is_default_namespace()
            && RESERVED_EXTERNAL_TOOL_NAMES.contains(&tool_name.name.as_str())
        {
            tracing::warn!(tool_name = %tool_name, "skipping external tool with reserved name");
            if self.tools.contains_key(&tool_name) {
                self.record_collision(tool_name);
            }
            return false;
        }

        let tool = self.prepare_tool(runtime, exposure);
        match self.tools.entry(tool_name) {
            Entry::Vacant(entry) => {
                entry.insert(tool);
                true
            }
            Entry::Occupied(entry) => {
                tracing::warn!(
                    tool_name = %entry.key(),
                    "skipping duplicate external tool that is already registered"
                );
                self.first_collision
                    .get_or_insert_with(|| entry.key().clone());
                false
            }
        }
    }

    pub(crate) fn record_collision(&mut self, tool_name: ToolName) {
        self.first_collision.get_or_insert(tool_name);
    }

    pub(crate) fn first_collision(&self) -> Option<&ToolName> {
        self.first_collision.as_ref()
    }

    pub(crate) fn remove(&mut self, tool_name: &ToolName) -> Option<Arc<dyn CoreToolRuntime>> {
        self.tools
            .shift_remove(&tool_name.clone().with_default_namespace())
            .map(|tool| tool.runtime)
    }

    pub(crate) fn entries(&self) -> impl Iterator<Item = &RegisteredTool> {
        self.tools.values()
    }

    pub(crate) fn entries_mut(&mut self) -> impl Iterator<Item = &mut RegisteredTool> {
        self.tools.values_mut()
    }

    pub(crate) fn indirect_namespace_prefixes<'a>(
        &self,
        prefixes: Option<&'a codex_protocol::openai_models::IndirectDescriptionPrefixes>,
    ) -> Result<
        codex_tools::IndirectNamespacePrefixes<'a>,
        codex_tools::IndirectNamespacePrefixConflict,
    > {
        let builtin_tools = self
            .tools
            .iter()
            .filter(|(_, tool)| !tool.runtime.is_third_party_tool())
            .map(|(name, _)| name);
        codex_tools::IndirectNamespacePrefixes::new(prefixes, self.mcp_namespaces(), builtin_tools)
    }

    /// Returns configured MCP server names and their registered callable namespaces.
    pub(crate) fn mcp_namespaces(&self) -> impl Iterator<Item = (&str, &str)> {
        self.tools.iter().filter_map(|(name, tool)| {
            Some((tool.runtime.mcp_server_name()?, name.namespace.as_deref()?))
        })
    }

    pub(crate) fn deferred_tool_namespaces(&self) -> BTreeMap<String, String> {
        let mut namespaces = BTreeMap::<String, String>::new();
        for (name, tool) in &self.tools {
            if !tool.exposure.is_deferred() || name.is_default_namespace() {
                continue;
            }
            let Some(namespace) = &name.namespace else {
                continue;
            };
            let existing_description = namespaces.entry(namespace.clone()).or_default();
            if !existing_description.trim().is_empty() {
                continue;
            }
            let owned_spec;
            let spec = if let Some(spec) = tool.runtime.immutable_spec() {
                spec.as_ref()
            } else {
                owned_spec = tool.runtime.spec();
                &owned_spec
            };
            let description = match spec {
                ToolSpec::Namespace(namespace) => namespace.description.as_str(),
                ToolSpec::Function(_)
                | ToolSpec::Freeform(_)
                | ToolSpec::ToolSearch { .. }
                | ToolSpec::WebSearch { .. } => "",
            };
            if !description.trim().is_empty() {
                *existing_description = description.to_string();
            }
        }
        namespaces
    }

    #[cfg(test)]
    pub(crate) fn empty_for_test() -> Self {
        Self::from_tools(std::iter::empty())
    }

    #[cfg(test)]
    pub(crate) fn with_handler_for_test<T>(handler: Arc<T>) -> Self
    where
        T: CoreToolRuntime + 'static,
    {
        Self::from_tools([handler as Arc<dyn CoreToolRuntime>])
    }

    pub(crate) fn tool(&self, name: &ToolName) -> Option<Arc<dyn CoreToolRuntime>> {
        self.registered_tool(name)
            .map(|tool| Arc::clone(&tool.runtime))
    }

    pub(crate) fn registered_tool(&self, name: &ToolName) -> Option<&RegisteredTool> {
        self.tools.get(&name.clone().with_default_namespace())
    }

    #[cfg(test)]
    pub(crate) fn tool_names_for_test(&self) -> Vec<ToolName> {
        let mut names = self.tools.keys().cloned().collect::<Vec<_>>();
        names.sort();
        names
    }

    #[cfg(test)]
    pub(crate) fn tool_exposure(&self, name: &ToolName) -> Option<ToolExposure> {
        self.tools
            .get(&name.clone().with_default_namespace())
            .map(|tool| tool.exposure)
    }

    pub(crate) fn create_diff_consumer(
        &self,
        name: &ToolName,
    ) -> Option<Box<dyn ToolArgumentDiffConsumer>> {
        self.tool(name)?.create_diff_consumer()
    }

    pub(crate) fn supports_parallel_tool_calls(&self, name: &ToolName) -> Option<bool> {
        let tool = self.tools.get(&name.clone().with_default_namespace())?;
        Some(tool.exposure != ToolExposure::Hidden && tool.runtime.supports_parallel_tool_calls())
    }

    #[expect(
        clippy::await_holding_invalid_type,
        reason = "tool dispatch must keep active-turn accounting atomic"
    )]
    pub(crate) async fn dispatch_any_with_state(
        &self,
        mut invocation: ToolInvocation,
        call_state: Option<Arc<ToolCallState>>,
    ) -> Result<AnyToolResult, FunctionCallError> {
        let turn = &invocation.step_context.turn;
        // `exec` and `wait` carry the actual operations, so apply the guard to the
        // nested calls instead. A refused tool search would look like no matches.
        let name = &invocation.tool_name;
        let is_code_mode_control = name.is_default_namespace()
            && matches!(
                name.name.as_str(),
                super::code_mode::PUBLIC_TOOL_NAME | super::code_mode::WAIT_TOOL_NAME
            );
        let is_memo = name.namespace.as_deref() == Some("memo");
        let discovery = name.is_default_namespace()
            && name.name == codex_tools::TOOL_SEARCH_TOOL_NAME
            && self
                .registered_tool(name)
                .is_some_and(|tool| tool.is_trusted);
        let gated = !discovery
            && !is_memo
            && !is_code_mode_control
            && !matches!(invocation.payload, ToolPayload::ToolSearch { .. });
        if gated && turn.local_notes_available(&invocation.step_context.settings.model_info) {
            let guards = invocation.active_note_guards().await;
            if guards.saving.is_some()
                && !(name.is_default_namespace() && name.name == "new_context")
            {
                return Err(FunctionCallError::RespondToModel(
                    "Not run, and retrying will not help: the context limit was reached. Save your note with tools.memo__write_file inside exec, then call new_context.".into(),
                ));
            }
            // Refuse only once so a turn without a readable note can continue.
            if guards.consume_unread() {
                return Err(FunctionCallError::RespondToModel(
                    "Not run: this fresh window replaced an earlier one, so part of the request may already be done. If you have a saved note, read the newest one with tools.memo__read_file inside exec first. Then continue from where it stops.".into(),
                ));
            }
        }
        // Standalone dispatch has no outer task to reserve the ID for it.
        let standalone;
        let reservation = if let Some(state) = &call_state {
            &state.invocation
        } else {
            standalone = crate::agent::host::InvocationReservation::default();
            standalone.reserve(
                &invocation.session,
                &invocation.step_context.turn,
                &invocation.call_id,
            )?;
            &standalone
        };
        let cancellation_token = invocation.cancellation_token.clone();
        let tool_name = invocation.tool_name.clone();
        let call_id_owned = invocation.call_id.clone();
        let otel = invocation
            .step_context
            .session_telemetry
            .clone()
            .with_product_sku(
                invocation
                    .step_context
                    .turn
                    .config
                    .apps_mcp_product_sku
                    .as_deref(),
            );
        // TODO(anp): Reconcile these tags with TurnEnvironment::sandbox_context
        // instead of reporting the thread-wide backend for environment-scoped tools.
        let sandbox_tags = invocation
            .step_context
            .turn
            .turn_metadata_state
            .sandbox_tags;

        {
            let mut active = invocation
                .session
                .active_turn
                .lock()
                .or_cancel_tool(&cancellation_token)
                .await?;
            if let Some(active_turn) = active.as_mut() {
                let mut turn_state = active_turn
                    .turn_state
                    .lock()
                    .or_cancel_tool(&cancellation_token)
                    .await?;
                turn_state.tool_calls = turn_state.tool_calls.saturating_add(1);
            }
        }

        let dispatch_trace = ToolDispatchTrace::start(&invocation);
        let registered_tool = match self.registered_tool(&tool_name) {
            Some(tool) => tool,
            None => {
                let message = unsupported_tool_call_message(&invocation.payload, &tool_name);
                let log_payload = tool_log_payload(&invocation.payload, &invocation.source);
                let mut tool_result_tags = Vec::with_capacity(2);
                sandbox_tags.append_metric_tags(&mut tool_result_tags);
                otel.tool_result_with_tags(
                    &tool_name,
                    &call_id_owned,
                    log_payload.as_ref(),
                    Duration::ZERO,
                    /*success*/ false,
                    &message,
                    &tool_result_tags,
                    /*extra_trace_fields*/ &[],
                );
                let err = FunctionCallError::RespondToModel(message);
                dispatch_trace.record_failed(&err);
                return Err(err);
            }
        };
        let tool = Arc::clone(&registered_tool.runtime);
        let telemetry_tags = tool.telemetry_tags(&invocation);
        let mut tool_result_tags = Vec::with_capacity(2 + telemetry_tags.len() + 1);
        let mut extra_trace_fields = Vec::new();
        sandbox_tags.append_metric_tags(&mut tool_result_tags);
        for (key, value) in &telemetry_tags {
            if matches!(*key, "mcp_server" | "mcp_server_origin") {
                extra_trace_fields.push((*key, value.as_str()));
            } else {
                tool_result_tags.push((*key, value.as_str()));
            }
        }
        if !tool.matches_kind(&invocation.payload) {
            let message = format!("tool {tool_name} invoked with incompatible payload");
            let log_payload = tool_log_payload(&invocation.payload, &invocation.source);
            otel.tool_result_with_tags(
                &tool_name,
                &call_id_owned,
                log_payload.as_ref(),
                Duration::ZERO,
                /*success*/ false,
                &message,
                &tool_result_tags,
                &extra_trace_fields,
            );
            let err = FunctionCallError::Fatal(message);
            dispatch_trace.record_failed(&err);
            return Err(err);
        }

        let fail_before_execution =
            async |dispatch_trace: ToolDispatchTrace,
                   invocation: &ToolInvocation,
                   err: FunctionCallError| {
                let log_payload = tool_log_payload(&invocation.payload, &invocation.source);
                otel.tool_result_with_tags(
                    &tool_name,
                    &call_id_owned,
                    log_payload.as_ref(),
                    Duration::ZERO,
                    /*success*/ false,
                    &err.to_string(),
                    &tool_result_tags,
                    &extra_trace_fields,
                );
                dispatch_trace.record_failed(&err);
                notify_tool_finish_if_unclaimed(
                    invocation,
                    call_state.as_deref(),
                    ToolCallOutcome::Failed {
                        handler_executed: false,
                    },
                )
                .await;
                err
            };
        let environments = match tool.live_environment_resolver() {
            Some(resolve) => resolve(&invocation).await,
            None => tool.environments_for_input(&invocation),
        };
        invocation.environments = match environments {
            Ok(environments) => environments,
            Err(err) => return Err(fail_before_execution(dispatch_trace, &invocation, err).await),
        };
        if registered_tool.native_review == NativeReview::Required
            && let Err(err) = super::review_native_tool_call(&invocation).await
        {
            return Err(fail_before_execution(dispatch_trace, &invocation, err).await);
        }

        // Environment resolution and review may have waited.
        let mut start_denial = invocation.session.tool_start_denial();
        let mut invocation_guard = None;
        if matches!(start_denial, Ok(None)) {
            invocation_guard = reservation.activate(&invocation);
            if tool.mcp_server_name().is_none() {
                let _ = notify_tool_start(&invocation, /*mcp_tool*/ None)
                    .or_cancel_tool(&cancellation_token)
                    .await?;
            }
            // The rollout can stop while the start observer waits.
            start_denial = invocation.session.tool_start_denial();
        }
        let reason = match start_denial {
            Ok(reason) => reason,
            Err(error) => {
                let err = FunctionCallError::Fatal(error.to_string());
                return Err(fail_before_execution(dispatch_trace, &invocation, err).await);
            }
        };
        if let Some(reason) = reason {
            drop(invocation_guard);
            let result = AnyToolResult {
                call_id: invocation.call_id.clone(),
                payload: invocation.payload.clone(),
                result: Box::new(AbortedToolOutput {
                    message: format!("aborted before handler start: {reason}"),
                }),
            };
            dispatch_trace.record_result(&invocation, &result, ExecutionStatus::Aborted);
            notify_tool_finish_if_unclaimed(
                &invocation,
                call_state.as_deref(),
                ToolCallOutcome::Aborted,
            )
            .await;
            return Ok(result);
        }

        if let Some(command) = shell_script_for_invocation(&invocation) {
            let parsed = parse_shell_script(&command);
            let mut categories = parsed.iter().map(|command| match command {
                ParsedCommand::Read { .. } => "read",
                ParsedCommand::ListFiles { .. } => "list_files",
                ParsedCommand::Search { .. } => "search",
                ParsedCommand::Unknown { .. } => "unknown",
            });
            let category = match categories.next() {
                Some(first) if categories.all(|category| category == first) => first,
                Some(_) => "mixed",
                None => "unknown",
            };
            tool_result_tags.push(("command_category", category));
        }

        let log_payload = tool_log_payload(&invocation.payload, &invocation.source);

        let result = otel
            .log_tool_result_with_tags(
                &tool_name,
                &call_id_owned,
                log_payload.as_ref(),
                &tool_result_tags,
                &extra_trace_fields,
                || handle_any_tool(tool.as_ref(), invocation.clone(), call_state.as_deref()),
                |result| {
                    (
                        result.result.log_output(),
                        result.result.success_for_logging(),
                    )
                },
            )
            .await;
        let success = match &result {
            Ok(result) => result.result.success_for_logging(),
            Err(_) => false,
        };
        emit_metric_for_tool_read(&invocation, success);
        let lifecycle_outcome = match &result {
            Ok(result) if result.result.was_aborted() => ToolCallOutcome::Aborted,
            Ok(_) => ToolCallOutcome::Completed { success },
            Err(FunctionCallError::Blocked(_)) => ToolCallOutcome::Blocked,
            Err(FunctionCallError::FailedBeforeExecution(_)) => ToolCallOutcome::Failed {
                handler_executed: false,
            },
            Err(_) => ToolCallOutcome::Failed {
                handler_executed: true,
            },
        };
        let outcome = if tool.finishes_on_cancellation() && cancellation_token.is_cancelled() {
            ToolCallOutcome::Aborted
        } else {
            lifecycle_outcome
        };
        drop(invocation_guard);
        notify_tool_finish_if_unclaimed(&invocation, call_state.as_deref(), outcome).await;

        match result {
            Ok(result) if result.result.was_aborted() => {
                dispatch_trace.record_result(&invocation, &result, ExecutionStatus::Aborted);
                Ok(result)
            }
            Ok(result) => {
                if result
                    .result
                    .memo_record()
                    .is_some_and(|record| record.activity == MemoActivity::NoteRead)
                {
                    invocation.active_note_guards().await.confirm_read();
                }
                tool.on_tool_result_accepted(&invocation, result.result.as_ref());
                let status = if success {
                    ExecutionStatus::Completed
                } else {
                    ExecutionStatus::Failed
                };
                dispatch_trace.record_result(&invocation, &result, status);
                Ok(result)
            }
            Err(err) => {
                dispatch_trace.record_failed(&err);
                Err(err)
            }
        }
    }
}

async fn notify_tool_finish_if_unclaimed(
    invocation: &ToolInvocation,
    call_state: Option<&ToolCallState>,
    outcome: ToolCallOutcome,
) -> bool {
    if call_state.is_some_and(|state| state.terminal_outcome.set(outcome).is_err()) {
        return false;
    }

    notify_tool_finish(invocation, outcome).await;
    true
}

async fn handle_any_tool(
    tool: &dyn CoreToolRuntime,
    invocation: ToolInvocation,
    call_state: Option<&ToolCallState>,
) -> Result<AnyToolResult, FunctionCallError> {
    let call_id = invocation.call_id.clone();
    let payload = invocation.payload.clone();
    if let Some(state) = call_state {
        let _ = state.handler_started_at.set(Instant::now());
    }
    let output = tool.handle(invocation.clone()).await?;
    let result = AnyToolResult {
        call_id,
        payload,
        result: output,
    };
    if result.result.contains_external_context()
        && invocation
            .step_context
            .turn
            .config
            .memories
            .disable_on_external_context
    {
        state_db::mark_thread_memory_mode_polluted(
            invocation.session.services.state_db.as_deref(),
            invocation.session.thread_id,
            "tool_output",
        )
        .or_cancel_tool(&invocation.cancellation_token)
        .await?;
    }
    Ok(result)
}

fn unsupported_tool_call_message(payload: &ToolPayload, tool_name: &ToolName) -> String {
    match payload {
        ToolPayload::Custom { .. } => format!("unsupported custom tool call: {tool_name}"),
        _ => format!("unsupported call: {tool_name}"),
    }
}
#[cfg(test)]
#[path = "registry_tests.rs"]
mod tests;
