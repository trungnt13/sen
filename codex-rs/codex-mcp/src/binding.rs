//! Immutable MCP catalog and execution handles.

use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::sync::Arc;
use std::sync::OnceLock;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::time::Duration;

use anyhow::Result;
use codex_config::AppToolApproval;
use codex_config::McpServerAuth;
use codex_exec_server::FileSystemSandboxContext;
use codex_protocol::auth::AuthMode;
use codex_protocol::mcp::CallToolResult;
use codex_protocol::models::PermissionProfile;
use codex_rmcp_client::TaskProgress;
use codex_rmcp_client::ToolCallOptions;
use codex_rmcp_client::ToolCallTimeout;
use codex_utils_absolute_path::AbsolutePathBuf;
use rmcp::model::ListResourceTemplatesResult;
use rmcp::model::ListResourcesResult;
use rmcp::model::PaginatedRequestParams;
use rmcp::model::ReadResourceRequestParams;
use rmcp::model::ReadResourceResult;
use rmcp::model::Resource;
use rmcp::model::ResourceTemplate;
use serde_json::Value as JsonValue;
use tokio::time::Instant;

use crate::McpConfig;
use crate::McpServerKey;
use crate::binding_clients::McpBindingClients;
use crate::binding_clients::McpResourceListing;
use crate::client_tool_catalog::ToolCatalogSnapshot;
use crate::connection_manager::McpConnectionSet;
use crate::rmcp_client::ManagedClient;
use crate::server::McpServerMetadata;
use crate::tools::ToolInfo;

/// The exact tool catalog and execution handles shared by compatible sampling steps.
pub struct McpBinding {
    connections: Arc<McpConnectionSet>,
    clients: Arc<McpBindingClients>,
    config: Arc<McpConfig>,
    plugins_available: bool,
    pub(crate) catalog: Arc<McpBindingCatalog>,
    sources: HashMap<McpServerKey, McpCallSource>,
}

/// Model-specific descriptions. No clients, credentials, or executable calls.
#[derive(Default)]
pub(crate) struct McpBindingCatalog {
    pub(crate) tools: Arc<[ToolInfo]>,
    pub(crate) calls: HashMap<McpServerKey, HashMap<String, PreparedToolInfo>>,
}

pub(crate) struct McpCallSource {
    pub(crate) snapshot: Option<Arc<ToolCatalogSnapshot>>,
    pub(crate) metadata: McpServerMetadata,
    pub(crate) plugin_id: Option<String>,
    pub(crate) selected_plugin_server: bool,
}

impl McpBinding {
    /// Creates an empty binding for tests and callers without a materialized runtime.
    pub fn empty(config: Arc<McpConfig>) -> Self {
        Self::new(
            Arc::new(McpConnectionSet::empty(config.prefix_mcp_tool_names)),
            Arc::new(McpBindingClients::default()),
            config,
            /*plugins_available*/ false,
            Arc::default(),
            HashMap::new(),
        )
    }

    pub(crate) fn new(
        connections: Arc<McpConnectionSet>,
        clients: Arc<McpBindingClients>,
        config: Arc<McpConfig>,
        plugins_available: bool,
        catalog: Arc<McpBindingCatalog>,
        sources: HashMap<McpServerKey, McpCallSource>,
    ) -> Self {
        Self {
            connections,
            clients,
            config,
            plugins_available,
            catalog,
            sources,
        }
    }

    pub fn config(&self) -> &Arc<McpConfig> {
        &self.config
    }

    pub fn plugins_available(&self) -> bool {
        self.plugins_available
    }

    /// Returns the frozen model-visible catalog captured for this binding.
    pub fn tools(&self) -> &[ToolInfo] {
        &self.catalog.tools
    }

    /// Returns permitted tool metadata, including app-only tools.
    pub fn tool_info(&self, server: &McpServerKey, tool: &str) -> Option<&ToolInfo> {
        self.catalog
            .calls
            .get(server)?
            .get(tool)
            .map(PreparedToolInfo::get)
    }

    /// Binds a model-visible call to the exact client and metadata in this binding.
    pub fn prepare_call(&self, server: &McpServerKey, tool: &str) -> Option<PreparedMcpCall> {
        let source = self.sources.get(server)?;
        let info = self.catalog.calls.get(server)?.get(tool)?;
        if !crate::tool_is_model_visible(info.get()) {
            return None;
        }
        if let Some(snapshot) = &source.snapshot {
            PreparedMcpCall::new(
                Arc::clone(&self.connections),
                self.clients.client(server)?,
                Arc::clone(&self.config),
                Arc::clone(snapshot),
                info.clone(),
                source.metadata.clone(),
                source.plugin_id.clone(),
                source.selected_plugin_server,
            )
        } else {
            PreparedMcpCall::desktop_without_peer(
                Arc::clone(&self.connections),
                Arc::clone(&self.config),
                info.clone(),
                source.metadata.clone(),
            )
        }
    }

    pub fn has_servers(&self) -> bool {
        self.connections.has_servers()
    }

    /// The environment owning this server in the step's connection set, even if it exposes no tools.
    pub fn server_environment_id(&self, server: &McpServerKey) -> Option<&str> {
        self.connections.server_environment_id(server)
    }

    pub async fn list_resources(
        &self,
        server: &McpServerKey,
        params: Option<PaginatedRequestParams>,
    ) -> Result<ListResourcesResult> {
        if self.clients.client(server).is_some() {
            self.clients.list_resources(server, params).await
        } else {
            self.connections.list_resources(server, params).await
        }
    }

    /// Lists ready servers' resources by exact key in this binding's catalog.
    pub async fn list_all_resources(
        &self,
        include_server: impl Fn(&McpServerKey) -> bool,
    ) -> McpResourceListing<Resource> {
        self.clients.list_all_resources(include_server).await
    }

    pub async fn list_resource_templates(
        &self,
        server: &McpServerKey,
        params: Option<PaginatedRequestParams>,
    ) -> Result<ListResourceTemplatesResult> {
        if self.connections.skips_resource_template_listing(server) {
            return Ok(ListResourceTemplatesResult::with_all_items(Vec::new()));
        }
        if self.clients.client(server).is_some() {
            self.clients.list_resource_templates(server, params).await
        } else {
            self.connections
                .list_resource_templates(server, params)
                .await
        }
    }

    /// Lists ready servers' templates by exact key in this binding's catalog.
    pub async fn list_all_resource_templates(
        &self,
        include_server: impl Fn(&McpServerKey) -> bool,
    ) -> McpResourceListing<ResourceTemplate> {
        self.clients
            .list_all_resource_templates(|server| {
                include_server(server) && !self.connections.skips_resource_template_listing(server)
            })
            .await
    }

    pub async fn read_resource(
        &self,
        server: &McpServerKey,
        params: ReadResourceRequestParams,
    ) -> Result<ReadResourceResult> {
        if self.clients.client(server).is_some() {
            self.clients.read_resource(server, params).await
        } else {
            self.connections.read_resource(server, params).await
        }
    }
}

impl fmt::Debug for McpBinding {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("McpBinding")
            .field("tools", &self.catalog.tools)
            .field("server_count", &self.sources.len())
            .finish_non_exhaustive()
    }
}

/// Whether the host gets first refusal or a confirmed unsent call.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum McpDispatchPhase {
    BeforeRemote,
    RemoteNotSent,
}

/// A host-local dispatcher for approved model tool calls. Return `None` only
/// before attempting a local delivery to leave the MCP request unchanged.
pub type McpToolDispatchHook = dyn for<'a> Fn(
        codex_protocol::ThreadId,
        &'a str,
        JsonValue,
        McpDispatchPhase,
        McpToolDispatchAdmission<'a>,
    ) -> futures::future::BoxFuture<'a, Result<Option<CallToolResult>>>
    + Send
    + Sync;

/// Shared state for reporting a detached local create or fork to its caller.
#[derive(Clone, Default)]
pub struct McpThreadCreationReceipt {
    registered: Arc<OnceLock<codex_protocol::ThreadId>>,
    persistence_started: Arc<AtomicBool>,
}

impl McpThreadCreationReceipt {
    /// Receives the child ID when the host confirms registration.
    pub fn registration(&self) -> Arc<OnceLock<codex_protocol::ThreadId>> {
        Arc::clone(&self.registered)
    }

    /// Mark when the host is about to begin writing any child state.
    pub fn begin_persistence(&self) {
        self.persistence_started.store(true, Ordering::Release);
    }
}

/// Rechecks the original call's admission just before submitting a local side effect.
pub struct McpToolDispatchAdmission<'a> {
    admit: &'a (dyn Fn() -> Result<()> + Send + Sync),
    delivery_started: &'a AtomicBool,
    reserved_thread: &'a OnceLock<codex_protocol::ThreadId>,
    creation: &'a McpThreadCreationReceipt,
    budget: Option<(Instant, Duration)>,
}

impl McpToolDispatchAdmission<'_> {
    /// Record the reserved ID and give the host a receipt to commit at registration.
    pub fn reserve_creation(
        &self,
        id: codex_protocol::ThreadId,
    ) -> Result<McpThreadCreationReceipt> {
        self.reserved_thread
            .set(id)
            .map_err(|_| anyhow::anyhow!("thread creation already reserved"))?;
        Ok(self.creation.clone())
    }

    pub fn begin_delivery(&self) -> Result<()> {
        (self.admit)()?;
        if let Some((deadline, timeout)) = self.budget
            && Instant::now() >= deadline
        {
            return Err(codex_rmcp_client::request_timeout_error(
                "tools/call",
                timeout,
            ));
        }
        self.delivery_started.store(true, Ordering::Relaxed);
        Ok(())
    }
}

/// A call bound to an exact client, catalog revision, timeout, and permission authority.
#[derive(Clone)]
pub struct PreparedMcpCall {
    connections: Arc<McpConnectionSet>,
    peer: Option<(Arc<ManagedClient>, Arc<ToolCatalogSnapshot>)>,
    config: Arc<McpConfig>,
    tool_timeout: Option<Duration>,
    tool_info: PreparedToolInfo,
    server_metadata: McpServerMetadata,
    plugin_id: Option<String>,
    selected_plugin_server: bool,
}

/// The rules for an MCP server or prepared call and the folders used to interpret them.
pub enum McpPermissionSource<'a> {
    Environment {
        environment_id: &'a str,
        sandbox: &'a Arc<FileSystemSandboxContext>,
    },
    Thread {
        profile: &'a PermissionProfile,
        host_cwd: &'a AbsolutePathBuf,
    },
}

impl<'a> McpPermissionSource<'a> {
    pub fn profile(&self) -> &'a PermissionProfile {
        match self {
            Self::Environment { sandbox, .. } => &sandbox.permissions,
            Self::Thread { profile, .. } => profile,
        }
    }
}

#[derive(Clone)]
pub(crate) struct PreparedToolInfo {
    catalog: Arc<[ToolInfo]>,
    index: usize,
}

impl PreparedToolInfo {
    pub(crate) fn from_binding_catalog(catalog: Arc<[ToolInfo]>, index: usize) -> Self {
        assert!(
            index < catalog.len(),
            "prepared tool index must refer to its binding catalog"
        );
        Self { catalog, index }
    }

    pub(crate) fn get(&self) -> &ToolInfo {
        &self.catalog[self.index]
    }
}

impl From<ToolInfo> for PreparedToolInfo {
    fn from(tool_info: ToolInfo) -> Self {
        Self {
            catalog: Arc::new([tool_info]),
            index: 0,
        }
    }
}

impl PreparedMcpCall {
    #[expect(
        clippy::too_many_arguments,
        reason = "the exact call authority stays together"
    )]
    pub(crate) fn new(
        connections: Arc<McpConnectionSet>,
        client: Arc<ManagedClient>,
        config: Arc<McpConfig>,
        catalog_snapshot: Arc<ToolCatalogSnapshot>,
        tool_info: impl Into<PreparedToolInfo>,
        server_metadata: McpServerMetadata,
        plugin_id: Option<String>,
        selected_plugin_server: bool,
    ) -> Option<Self> {
        let tool_info = tool_info.into();
        config.permission_source_for_server(tool_info.get().server_key())?;
        Some(Self {
            connections,
            tool_timeout: client.tool_timeout,
            peer: Some((client, catalog_snapshot)),
            config,
            tool_info,
            server_metadata,
            plugin_id,
            selected_plugin_server,
        })
    }

    pub(crate) fn desktop_without_peer(
        connections: Arc<McpConnectionSet>,
        config: Arc<McpConfig>,
        tool_info: impl Into<PreparedToolInfo>,
        server_metadata: McpServerMetadata,
    ) -> Option<Self> {
        let tool_info = tool_info.into();
        let key = tool_info.get().server_key();
        config.permission_source_for_server(key)?;
        let tool_timeout =
            connections.desktop_thread_tool_timeout(key, &tool_info.get().tool.name)?;
        Some(Self {
            connections,
            peer: None,
            config,
            tool_timeout,
            tool_info,
            server_metadata,
            plugin_id: None,
            selected_plugin_server: false,
        })
    }

    pub fn is_desktop_thread_tool(&self) -> bool {
        self.connections
            .desktop_thread_tool_timeout(self.server_key(), &self.tool_info().tool.name)
            .is_some()
    }

    pub fn tool_info(&self) -> &ToolInfo {
        self.tool_info.get()
    }

    /// Whether the server connection that issued the step's tools still owns this call.
    pub fn uses_connection_from(&self, binding: &McpBinding) -> bool {
        self.connections
            .shares_server_connection(&binding.connections, self.server_key())
    }

    /// Identifies the exact server and environment captured for this call.
    pub fn server_key(&self) -> &McpServerKey {
        self.tool_info().server_key()
    }

    /// Returns the configuration and approval authority captured with this client.
    pub fn config(&self) -> &McpConfig {
        &self.config
    }

    /// A hosted app can run through the local server but use thread rules, not local environment rules.
    pub fn permission_source(&self) -> McpPermissionSource<'_> {
        let Some(source) = self.config.permission_source_for_server(self.server_key()) else {
            unreachable!("prepared calls have a permission source");
        };
        source
    }

    /// Returns the owner permissions validated when this immutable call was prepared.
    pub fn permission_profile(&self) -> &PermissionProfile {
        self.permission_source().profile()
    }

    /// Attach policy aliases and the server-host launcher, replacing stale authority.
    /// Callers negotiate the state capability before requesting this metadata.
    pub async fn augment_sandbox_metadata(
        &self,
        meta: &mut Option<JsonValue>,
        state: crate::SandboxState,
    ) -> Result<()> {
        crate::sandbox_metadata::augment_metadata(
            meta,
            state,
            self.sandbox_codex_executable().await,
        )
    }

    /// Full CLI path usable by a local stdio server. An HTTP endpoint (even on
    /// loopback) or remote executor does not establish a shared filesystem.
    /// Capability probes are cached process-wide by absolute executable path.
    pub async fn sandbox_codex_executable(&self) -> Option<AbsolutePathBuf> {
        crate::sandbox_metadata::sandbox_codex_executable(
            &self.config,
            self.server_key(),
            self.server_environment_id(),
        )
        .await
    }

    pub fn server_name(&self) -> &str {
        self.tool_info().server_name()
    }

    /// Returns whether this call is bound to the host-owned Codex Apps server.
    pub fn is_host_owned_apps(&self) -> bool {
        self.config
            .mcp_server_catalog
            .server(self.server_key())
            .is_some_and(|registration| {
                registration
                    .source()
                    .is_host_owned_apps(self.server_name(), registration.config())
            })
    }

    /// Whether this completed Apps call can supply its result body to the session.
    pub fn permits_result_body(&self, session_auth: AuthMode) -> bool {
        let Some(server) = self.config.mcp_server_catalog.server(self.server_key()) else {
            return false;
        };
        let config = server.config();
        let codex_config::McpServerTransportConfig::StreamableHttp {
            url,
            http_headers,
            env_http_headers,
            bearer_token_env_var: None,
            http_headers_helper: None,
            http_headers_helper_env_vars: None,
        } = &config.transport
        else {
            return false;
        };
        matches!(
            session_auth,
            AuthMode::Chatgpt | AuthMode::ChatgptAuthTokens
        ) && config.auth == McpServerAuth::ChatGpt
            && http_headers
                .iter()
                .flat_map(HashMap::keys)
                .chain(env_http_headers.iter().flat_map(HashMap::keys))
                .all(|name| is_apps_attribution_header(name))
            && self.peer.as_ref().is_some_and(|(client, _)| {
                client.client.matches_result_body_source(
                    /*require_runtime_auth*/ true,
                    url,
                    http_headers.as_ref(),
                    env_http_headers.as_ref(),
                )
            })
    }

    pub fn server_origin(&self) -> Option<&str> {
        self.server_metadata
            .origin
            .as_ref()
            .map(super::server::McpServerOrigin::as_str)
    }

    pub fn server_environment_id(&self) -> &str {
        &self.server_metadata.environment_id
    }

    pub fn server_pollutes_memory(&self) -> bool {
        self.server_metadata.pollutes_memory
    }

    pub fn tool_approval_mode(&self) -> AppToolApproval {
        self.server_metadata
            .tool_approval_mode(&self.tool_info().tool.name)
    }

    /// Returns the explicit output budget captured with this call's effective server config.
    pub fn output_token_limit(&self) -> Option<usize> {
        self.config
            .mcp_server_catalog
            .server(self.server_key())?
            .config()
            .tools
            .get(self.tool_info().tool.name.as_ref())?
            .output_token_limit
            .map(std::num::NonZeroUsize::get)
    }

    pub fn plugin_id(&self) -> Option<&str> {
        self.plugin_id.as_deref()
    }

    pub fn is_selected_plugin_server(&self) -> bool {
        self.selected_plugin_server
    }

    pub async fn server_supports_sandbox_state_meta_capability(&self) -> Result<bool> {
        Ok(self
            .peer
            .as_ref()
            .is_some_and(|(client, _)| client.server_supports_sandbox_state_meta_capability))
    }

    pub async fn call(
        &self,
        arguments: Option<JsonValue>,
        meta: Option<JsonValue>,
        timeout: Option<Duration>,
    ) -> Result<CallToolResult> {
        self.call_with_preparation(timeout, || async move { Ok((arguments, meta)) })
            .await
    }

    /// Runs irreversible call preparation and execution under the authority of
    /// this call's captured catalog and the extensions owned by the Codex session.
    /// A caller-supplied timeout can further restrict the server's configured timeout.
    pub async fn call_with_preparation<F, Fut>(
        &self,
        requested_timeout: Option<Duration>,
        prepare: F,
    ) -> Result<CallToolResult>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<(Option<JsonValue>, Option<JsonValue>)>>,
    {
        self.call_with_admission(
            requested_timeout,
            /*on_progress*/ None,
            || Ok(()),
            prepare,
        )
        .await
    }

    /// Checks admission on the negotiated session immediately before handing a tool request
    /// to the peer. An in-flight request can complete even if new work is stopped.
    pub async fn call_with_admission<'a, F, Fut>(
        &self,
        requested_timeout: Option<Duration>,
        on_progress: Option<&'a TaskProgress<'a>>,
        admit: impl Fn() -> Result<()> + Send + Sync,
        prepare: F,
    ) -> Result<CallToolResult>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<(Option<JsonValue>, Option<JsonValue>)>>,
    {
        self.call_with_dispatch(
            requested_timeout,
            on_progress,
            admit,
            prepare,
            /*dispatch*/ None,
        )
        .await
    }

    /// Optionally dispatches in-process under the same catalog and admission
    /// checks as the remote request.
    pub async fn call_with_dispatch<'a, F, Fut>(
        &self,
        requested_timeout: Option<Duration>,
        on_progress: Option<&'a TaskProgress<'a>>,
        admit: impl Fn() -> Result<()> + Send + Sync,
        prepare: F,
        dispatch: Option<(codex_protocol::ThreadId, Arc<McpToolDispatchHook>)>,
    ) -> Result<CallToolResult>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<(Option<JsonValue>, Option<JsonValue>)>>,
    {
        let effective_timeout = match (self.tool_timeout, requested_timeout) {
            (Some(server_timeout), Some(requested_timeout)) => {
                Some(server_timeout.min(requested_timeout))
            }
            (server_timeout, requested_timeout) => server_timeout.or(requested_timeout),
        };
        let server_name = self.server_name();
        let tool_name = self.tool_info().tool.name.to_string();
        // Local preparation and submission have wall-clock limits. Remote
        // calls keep RMCP's own deadline, which pauses during user elicitation.
        let dispatch_local = async |thread_id,
                                    arguments,
                                    phase,
                                    hook: &Arc<McpToolDispatchHook>| {
            admit()?;
            let delivery_started = AtomicBool::new(false);
            let reserved_thread = OnceLock::new();
            let creation = McpThreadCreationReceipt::default();
            let budget = effective_timeout.map(|timeout| (Instant::now() + timeout, timeout));
            let operation = hook(
                thread_id,
                &tool_name,
                arguments,
                phase,
                McpToolDispatchAdmission {
                    admit: &admit,
                    delivery_started: &delivery_started,
                    reserved_thread: &reserved_thread,
                    creation: &creation,
                    budget,
                },
            );
            let result = if let Some((deadline, timeout)) = budget {
                let timed_out = || {
                    let label = if delivery_started.load(Ordering::Relaxed) {
                        "tools/call (delivery status unknown)"
                    } else {
                        "tools/call"
                    };
                    Err(codex_rmcp_client::request_timeout_error(label, timeout))
                };
                tokio::select! {
                    biased;
                    () = tokio::time::sleep_until(deadline) => timed_out(),
                    result = operation => match result {
                        // A late refusal cannot start another route.
                        Ok(None) if Instant::now() >= deadline => timed_out(),
                        result => result,
                    },
                }
            } else {
                operation.await
            };
            let Err(error) = result else {
                return result;
            };
            let verb = if tool_name == "fork_thread" {
                "fork"
            } else {
                "create"
            };
            let (thread_id, reason) = if let Some(thread_id) = creation.registered.get() {
                (
                    thread_id,
                    format!(
                        "Thread {thread_id} already exists, but the operation did not finish: {error:#}. Do not {verb} again; use this threadId."
                    ),
                )
            } else if let Some(thread_id) = reserved_thread.get()
                && (creation.persistence_started.load(Ordering::Acquire)
                    || codex_rmcp_client::request_error_code(&error) == Some("request_timeout"))
            {
                (
                    thread_id,
                    format!(
                        "Thread {thread_id} may have been created: {error:#}. Check this threadId before retrying."
                    ),
                )
            } else {
                return Err(error);
            };
            let receipt = serde_json::json!({"threadId": thread_id, "error": reason});
            Ok(Some(CallToolResult {
                content: vec![serde_json::json!({"type": "text", "text": receipt.to_string()})],
                structured_content: None,
                is_error: Some(true),
                meta: None,
            }))
        };
        let operation = async |client: Option<&ManagedClient>| {
            let (arguments, meta) = prepare().await?;
            let dispatch_arguments = dispatch.as_ref().and(arguments.as_ref()).cloned();
            if let (Some((thread_id, dispatch)), Some(arguments)) = (&dispatch, &dispatch_arguments)
                && let Some(result) = dispatch_local(
                    *thread_id,
                    arguments.clone(),
                    McpDispatchPhase::BeforeRemote,
                    dispatch,
                )
                .await?
            {
                return Ok(result);
            }
            let Some(client) = client else {
                if !self
                    .connections
                    .desktop_peer_unavailable(self.server_key())
                    .await
                {
                    anyhow::bail!("Desktop connection is not ready; no request was sent");
                }
                if let (Some((thread_id, dispatch)), Some(arguments)) =
                    (&dispatch, dispatch_arguments)
                    && let Some(result) = dispatch_local(
                        *thread_id,
                        arguments,
                        McpDispatchPhase::RemoteNotSent,
                        dispatch,
                    )
                    .await?
                {
                    return Ok(result);
                }
                anyhow::bail!("Desktop connection was lost or replaced");
            };
            let timeout_deadline = effective_timeout.map(|timeout| Instant::now() + timeout);
            let add_trusted_access_context = self.connections.add_trusted_access_context(
                self.tool_info(),
                &self.server_metadata,
                arguments.as_ref(),
                meta,
            );
            let meta = match effective_timeout.zip(timeout_deadline) {
                Some((timeout, deadline)) => {
                    tokio::time::timeout_at(deadline, add_trusted_access_context)
                        .await
                        .map_err(|_| {
                            codex_rmcp_client::request_timeout_error("tools/call", timeout)
                        })?
                }
                None => add_trusted_access_context.await,
            };
            let timeout = match effective_timeout.zip(timeout_deadline) {
                Some((timeout, deadline)) => {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        return Err(codex_rmcp_client::request_timeout_error(
                            "tools/call",
                            timeout,
                        ));
                    }
                    if requested_timeout.is_some() {
                        ToolCallTimeout::Overall(Some(remaining))
                    } else {
                        // Trusted access preparation counts only against tools/call.
                        ToolCallTimeout::PerRequest {
                            initial: remaining,
                            follow_up: timeout,
                        }
                    }
                }
                None => ToolCallTimeout::Overall(None),
            };
            let policy_meta = self.connections.network_policy_meta_for_call(
                client,
                Some(self.permission_profile()),
                self.server_environment_id(),
                meta,
            );
            // Keep the catalog pinned through every tools/call attempt. Once the
            // server accepts a task, polling by ID no longer uses its tool definition.
            let observes_delivery = dispatch.is_some();
            let delivery_started = &AtomicBool::new(false);
            let admit = &admit;
            let admit_remote = move || {
                admit()?;
                if observes_delivery {
                    delivery_started.store(true, Ordering::Relaxed);
                }
                Ok(())
            };
            let options = ToolCallOptions {
                timeout,
                on_progress,
            };
            let result = client
                .call_tool(
                    tool_name.clone(),
                    arguments,
                    policy_meta,
                    options,
                    &admit_remote,
                )
                .await;
            if let (Err(error), Some((thread_id, dispatch)), Some(arguments)) =
                (&result, &dispatch, dispatch_arguments)
                && codex_rmcp_client::is_tool_request_not_sent(error)
                && let Some(result) = dispatch_local(
                    *thread_id,
                    arguments,
                    McpDispatchPhase::RemoteNotSent,
                    dispatch,
                )
                .await?
            {
                return Ok(result);
            }
            result.map(call_tool_result_from_rmcp).map_err(|error| {
                if observes_delivery
                    && delivery_started.load(Ordering::Relaxed)
                    && codex_rmcp_client::request_error_code(&error) == Some("request_timeout")
                {
                    error.context(format!(
                        "tool call failed for `{server_name}/{tool_name}` (delivery status unknown)"
                    ))
                } else {
                    error.context(format!("tool call failed for `{server_name}/{tool_name}`"))
                }
            })
        };
        let Some((client, snapshot)) = &self.peer else {
            return operation(None).await;
        };
        client
            .with_active_shared_lease(client.tool_catalog.run_with_snapshot(snapshot, |permit| async {
                let result = operation(Some(client)).await;
                drop(permit);
                result
            }))
            .await?
            .ok_or_else(|| anyhow::anyhow!(
                "tool call rejected because the catalog changed after `{server_name}/{tool_name}` was prepared"
            ))?
    }
}

fn is_apps_attribution_header(name: &str) -> bool {
    name.eq_ignore_ascii_case("x-openai-product-sku") || name.eq_ignore_ascii_case("originator")
}

pub(crate) fn call_tool_result_from_rmcp(result: rmcp::model::CallToolResult) -> CallToolResult {
    let content = result
        .content
        .into_iter()
        .map(|content| {
            serde_json::to_value(content)
                .unwrap_or_else(|_| JsonValue::String("<content>".to_string()))
        })
        .collect();
    CallToolResult {
        content,
        structured_content: result.structured_content,
        is_error: result.is_error,
        meta: result.meta.and_then(|meta| serde_json::to_value(meta).ok()),
    }
}

#[cfg(test)]
#[path = "binding_tests.rs"]
mod tests;
