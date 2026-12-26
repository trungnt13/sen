//! A Desktop link's endpoint and authentication rotate as one unit.

use crate::server::has_explicit_http_authorization;
use codex_config::McpServerConfig;
use codex_config::McpServerTransportConfig;
use codex_exec_server::ExecServerError;
use codex_exec_server::HttpClient;
use codex_exec_server::HttpRequestParams;
use codex_exec_server::HttpRequestResponse;
use codex_exec_server::HttpResponseBodyStream;
use futures::future::BoxFuture;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex;
use tokio_util::sync::CancellationToken;

pub(crate) const DESKTOP_LINK_LOST: &str = "Desktop connection was lost or replaced";

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct DesktopEndpoint {
    pub id: uuid::Uuid,
    pub headers: HashMap<String, String>,
}

impl DesktopEndpoint {
    pub(crate) fn from_config(config: &McpServerConfig) -> Option<Self> {
        if !config.enabled
            || !config.is_local_environment()
            || !has_explicit_http_authorization(config)
        {
            return None;
        }
        let McpServerTransportConfig::StreamableHttp {
            url, http_headers, ..
        } = &config.transport
        else {
            return None;
        };
        let id = uuid::Uuid::parse_str(url.strip_prefix("codex-desktop://")?).ok()?;
        let headers = http_headers.clone()?;
        // Reject malformed registrations up front. In particular, do not invalidate
        // a working generation with duplicate or unusable authorization headers.
        if headers
            .keys()
            .filter(|name| name.eq_ignore_ascii_case("authorization"))
            .count()
            != 1
            || headers.iter().any(|(name, value)| {
                http::HeaderName::from_bytes(name.as_bytes()).is_err()
                    || http::HeaderValue::from_str(value).is_err()
            })
        {
            return None;
        }
        Some(Self { id, headers })
    }
}

/// Latest explicitly registered Desktop endpoint for this app-server.
#[derive(Clone, Default)]
pub struct DesktopMcpRegistry(Arc<Mutex<Option<DesktopEndpoint>>>);

impl DesktopMcpRegistry {
    pub fn link(&self, config: &McpServerConfig) -> Option<DesktopMcpLink> {
        Some(DesktopMcpLink::new(
            self.clone(),
            Some(DesktopEndpoint::from_config(config)?),
        ))
    }

    /// Reserves a thread-owned link before Desktop has registered any peer.
    pub fn unregistered_link(&self) -> DesktopMcpLink {
        DesktopMcpLink::new(self.clone(), /*endpoint*/ None)
    }

    /// Publish an explicit registration only if it survived config resolution.
    pub fn publish_if_effective(&self, requested: &McpServerConfig, effective: &McpServerConfig) {
        if let Some(requested) = DesktopEndpoint::from_config(requested)
            && let Some(effective) = DesktopEndpoint::from_config(effective)
            && requested.id == effective.id
            && requested.headers.iter().all(|(name, value)| {
                effective
                    .headers
                    .iter()
                    .any(|(effective_name, effective_value)| {
                        name.eq_ignore_ascii_case(effective_name) && value == effective_value
                    })
            })
        {
            self.publish(&effective);
        }
    }

    fn publish(&self, endpoint: &DesktopEndpoint) {
        *self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(endpoint.clone());
    }
}

/// Host-owned state for one thread's already-authorized Desktop MCP registration.
/// Rebinding changes only the endpoint and static headers, never tool policy.
#[derive(Clone)]
pub struct DesktopMcpLink {
    registry: DesktopMcpRegistry,
    current: Arc<Mutex<(Option<DesktopEndpoint>, CancellationToken)>>,
}

impl std::fmt::Debug for DesktopMcpLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DesktopMcpLink").finish_non_exhaustive()
    }
}

impl DesktopMcpLink {
    fn new(registry: DesktopMcpRegistry, endpoint: Option<DesktopEndpoint>) -> Self {
        Self {
            registry,
            current: Arc::new(Mutex::new((endpoint, CancellationToken::new()))),
        }
    }

    /// Inherit the parent's current connection without publishing or sharing later rebinds.
    pub fn fork(&self) -> Self {
        Self::new(self.registry.clone(), self.snapshot().0)
    }

    pub(crate) fn socket_path(id: uuid::Uuid) -> std::io::Result<std::path::PathBuf> {
        Ok(codex_uds::prepare_shared_daemon_socket_directory()?.join(format!("desktop-{id}.sock")))
    }

    /// Whether this thread can name an explicitly registered Desktop peer.
    pub fn has_registration(&self) -> bool {
        self.current
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .0
            .is_some()
            || self
                .registry
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_some()
    }

    /// A missing path is a definite connection failure. Check the current generation
    /// on every retry, and prefer a newer registration if one is available.
    pub(crate) fn socket_exists(&self) -> std::io::Result<bool> {
        let (endpoint, generation) = self.snapshot();
        let Some(endpoint) = endpoint else {
            return Ok(false);
        };
        if Self::socket_path(endpoint.id)?.try_exists()? {
            return Ok(true);
        }
        self.connect_failed(&endpoint, &generation);
        let (current, _) = self.snapshot();
        if let Some(current) = current.filter(|current| current.id != endpoint.id) {
            return Self::socket_path(current.id)?.try_exists();
        }
        Ok(false)
    }

    pub(crate) async fn definitely_unavailable(&self) -> bool {
        let (endpoint, generation) = self.snapshot();
        let Some(endpoint) = endpoint else {
            return true;
        };
        let Ok(path) = Self::socket_path(endpoint.id) else {
            return false;
        };
        if let Ok(Err(error)) = tokio::time::timeout(
            std::time::Duration::from_millis(250),
            tokio::net::UnixStream::connect(path),
        )
        .await
            && matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
            )
        {
            self.connect_failed(&endpoint, &generation);
            // A replacement may be reachable. Do not opt into an offline mutation yet.
            return !generation.is_cancelled();
        }
        false
    }

    pub fn rebind(&self, config: &McpServerConfig) -> bool {
        let Some(endpoint) = DesktopEndpoint::from_config(config) else {
            return false;
        };
        let mut current = self
            .current
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.registry.publish(&endpoint);
        if current.0.as_ref() != Some(&endpoint) {
            current.1.cancel();
            *current = (Some(endpoint), CancellationToken::new());
        }
        true
    }

    pub(crate) fn snapshot(&self) -> (Option<DesktopEndpoint>, CancellationToken) {
        let mut current = self
            .current
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if current.0.is_none() {
            self.adopt_latest(&mut current);
        }
        current.clone()
    }

    fn connect_failed(&self, endpoint: &DesktopEndpoint, superseded: &CancellationToken) {
        let mut current = self
            .current
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if superseded.is_cancelled() || current.0.as_ref() != Some(endpoint) {
            return;
        }
        self.adopt_latest(&mut current);
    }

    fn adopt_latest(&self, current: &mut (Option<DesktopEndpoint>, CancellationToken)) {
        let latest = self
            .registry
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(latest) = latest
            .as_ref()
            .filter(|latest| current.0.as_ref() != Some(latest))
        {
            current.1.cancel();
            *current = (Some(latest.clone()), CancellationToken::new());
        }
    }
}

/// Keeps stale sessions from sending new requests and prevents the placeholder
/// URI from appearing as a network destination in request errors.
pub(crate) struct DesktopHttpClient {
    pub inner: Arc<dyn HttpClient>,
    pub superseded: CancellationToken,
    pub endpoint: DesktopEndpoint,
    pub link: DesktopMcpLink,
}

impl DesktopHttpClient {
    fn request_error(&self, error: ExecServerError) -> ExecServerError {
        tracing::debug!(%error, "Desktop MCP transport failed");
        if let ExecServerError::RequestNotSent(_) = error {
            self.link.connect_failed(&self.endpoint, &self.superseded);
            ExecServerError::RequestNotSent(DESKTOP_LINK_LOST.to_owned())
        } else {
            ExecServerError::HttpRequest(DESKTOP_LINK_LOST.to_owned())
        }
    }
}

impl HttpClient for DesktopHttpClient {
    fn http_request(
        &self,
        params: HttpRequestParams,
    ) -> BoxFuture<'_, Result<HttpRequestResponse, ExecServerError>> {
        Box::pin(async move {
            if self.superseded.is_cancelled() {
                return Err(ExecServerError::RequestNotSent(
                    DESKTOP_LINK_LOST.to_owned(),
                ));
            }
            self.inner
                .http_request(params)
                .await
                .map_err(|error| self.request_error(error))
        })
    }

    fn http_request_stream(
        &self,
        params: HttpRequestParams,
    ) -> BoxFuture<'_, Result<(HttpRequestResponse, HttpResponseBodyStream), ExecServerError>> {
        Box::pin(async move {
            if self.superseded.is_cancelled() {
                return Err(ExecServerError::RequestNotSent(
                    DESKTOP_LINK_LOST.to_owned(),
                ));
            }
            self.inner
                .http_request_stream(params)
                .await
                .map_err(|error| self.request_error(error))
        })
    }
}
