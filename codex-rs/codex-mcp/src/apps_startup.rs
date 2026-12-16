//! One-shot prefetch of the built-in, stateless Apps HTTP startup exchange.
//! The thread still constructs its own RMCP client, authenticates every request,
//! and parses each response. Never pool sessions, calls, or executable catalogs.
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::OnceLock;
use std::sync::Weak;

use codex_config::McpServerConfig;
use codex_config::McpServerTransportConfig;
use codex_connectors::ConnectorRuntimeContextKey;
use codex_http_client::HttpClientFactory;
use codex_login::AuthChangeState;
use codex_login::AuthManager;
use codex_login::CodexAuth;
use codex_protocol::mcp::ClientMcpExtensions;
use codex_rmcp_client::AppsPrefetch;
use rmcp::model::ElicitationCapability;

use crate::McpConfig;
use crate::McpConnectionPool;
use crate::McpRuntimeContext;
use crate::rmcp_client::mcp_initialize_request_params;

pub(crate) struct PreparedHttp {
    pub(crate) exchange: Weak<AppsPrefetch>,
    pub(crate) first_listing: Arc<OnceLock<PathBuf>>,
}

pub(crate) struct Slot {
    owner: Weak<AuthManager>,
    revision: AuthChangeState,
    account: ConnectorRuntimeContextKey,
    home: PathBuf,
    transport: HttpClientFactory,
    server: McpServerConfig,
    capability: ElicitationCapability,
    extensions: ClientMcpExtensions,
    exchange: Arc<AppsPrefetch>,
    first_listing: Arc<OnceLock<PathBuf>>,
}

impl McpConnectionPool {
    /// Offer a bounded, single-use exchange to the first matching thread.
    #[allow(clippy::too_many_arguments)]
    #[tracing::instrument(level = "debug", skip_all)]
    pub async fn prepare_apps(
        &self,
        server: McpServerConfig,
        home: PathBuf,
        capability: ElicitationCapability,
        manager: &Arc<AuthManager>,
        auth: &CodexAuth,
        context: McpRuntimeContext,
        extensions: ClientMcpExtensions,
        deadline: tokio::time::Instant,
    ) {
        let McpServerTransportConfig::StreamableHttp {
            url,
            http_headers,
            bearer_token_env_var: None,
            env_http_headers: None,
            http_headers_helper: None,
            ..
        } = &server.transport
        else {
            return;
        };
        if url != "https://chatgpt.com/backend-api/ps/mcp" {
            return;
        }
        let revision = *manager.auth_change_state_receiver().borrow();
        let params = mcp_initialize_request_params(capability.clone(), extensions.clone());
        let first_listing = Arc::new(OnceLock::new());
        let Some(exchange) = codex_rmcp_client::preload_stateless_apps(
            context.local_http_client(),
            http_headers.clone(),
            codex_model_provider::auth_provider_from_auth(auth),
            params,
            Arc::clone(&first_listing),
            deadline,
        )
        .await
        else {
            return;
        };
        let slot = Arc::new(Slot {
            owner: Arc::downgrade(manager),
            revision,
            account: codex_connectors::connector_runtime_context_key(Some(auth)),
            home,
            transport: context.http_client_factory(),
            server,
            capability,
            extensions,
            exchange,
            first_listing,
        });
        *self
            .apps
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Arc::downgrade(&slot);
        tracing::debug!("prepared Apps handshake");
        // The app-server owns cancellation. Keep even a claimed exchange weak
        // in the transport so unused replies expire on shutdown or auth change.
        tokio::time::sleep_until(deadline).await;
        drop(slot);
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn claim_apps(
        &self,
        config: &McpConfig,
        server: &McpServerConfig,
        manager: &Arc<AuthManager>,
        account: &ConnectorRuntimeContextKey,
        context: &McpRuntimeContext,
        extensions: &ClientMcpExtensions,
    ) -> Option<PreparedHttp> {
        let mut offer = self
            .apps
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let slot = offer.upgrade()?;
        if slot.server != *server
            || slot.capability != config.client.client_elicitation_capability
            || &slot.extensions != extensions
            || slot.home != config.codex_home
            || slot.transport != context.http_client_factory()
            || &slot.account != account
            || !slot.owner.ptr_eq(&Arc::downgrade(manager))
            || slot.revision != *manager.auth_change_state_receiver().borrow()
        {
            return None;
        }
        *offer = Weak::new();
        tracing::debug!("claimed Apps handshake");
        Some(PreparedHttp {
            exchange: Arc::downgrade(&slot.exchange),
            first_listing: Arc::clone(&slot.first_listing),
        })
    }
}
