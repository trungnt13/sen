use crate::attribution::PROXY_ATTRIBUTION_TOKEN_ENV_KEY;
use crate::config;
use crate::credential_broker::BROKERED_CREDENTIALS_ENV_KEY;
use crate::credential_broker::CREDENTIAL_BROKER_ACTIVE_ENV_KEY;
use crate::network_policy::NetworkPolicyDecider;
use crate::remote_config::RemoteCredentialMasking;
use crate::runtime::BlockedRequestObserver;
use crate::runtime::ConfigState;
use crate::state::NetworkProxyState;
use anyhow::Result;
use codex_utils_absolute_path::AbsolutePathBuf;
use serde::Deserialize;
use serde::Serialize;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::RwLock;

#[derive(Debug, Clone)]
pub struct Args {}

/// Selects how managed sandbox clients reach their logical proxy instance.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ManagedProxyRouting {
    /// Use shared SID-attributed ingress when available and dedicated listeners otherwise.
    #[default]
    SharedIngress,
    /// Reserve private loopback TCP ports for sandboxes that enforce endpoint access directly.
    DedicatedListeners,
}

#[derive(Clone)]
pub struct NetworkProxyBuilder {
    state: Option<Arc<NetworkProxyState>>,
    http_addr: Option<SocketAddr>,
    socks_addr: Option<SocketAddr>,
    managed_by_codex: bool,
    managed_proxy_routing: ManagedProxyRouting,
    policy_decider: Option<Arc<dyn NetworkPolicyDecider>>,
    blocked_request_observer: Option<Arc<dyn BlockedRequestObserver>>,
}

impl Default for NetworkProxyBuilder {
    fn default() -> Self {
        Self {
            state: None,
            http_addr: None,
            socks_addr: None,
            managed_by_codex: true,
            managed_proxy_routing: ManagedProxyRouting::default(),
            policy_decider: None,
            blocked_request_observer: None,
        }
    }
}

impl NetworkProxyBuilder {
    pub fn state(mut self, state: Arc<NetworkProxyState>) -> Self {
        self.state = Some(state);
        self
    }

    pub fn http_addr(mut self, addr: SocketAddr) -> Self {
        self.http_addr = Some(addr);
        self
    }

    pub fn socks_addr(mut self, addr: SocketAddr) -> Self {
        self.socks_addr = Some(addr);
        self
    }

    pub fn managed_by_codex(mut self, managed_by_codex: bool) -> Self {
        self.managed_by_codex = managed_by_codex;
        self
    }

    pub fn managed_proxy_routing(mut self, managed_proxy_routing: ManagedProxyRouting) -> Self {
        self.managed_proxy_routing = managed_proxy_routing;
        self
    }

    pub fn policy_decider<D>(mut self, decider: D) -> Self
    where
        D: NetworkPolicyDecider,
    {
        self.policy_decider = Some(Arc::new(decider));
        self
    }

    pub fn policy_decider_arc(mut self, decider: Arc<dyn NetworkPolicyDecider>) -> Self {
        self.policy_decider = Some(decider);
        self
    }

    pub fn blocked_request_observer<O>(mut self, observer: O) -> Self
    where
        O: BlockedRequestObserver,
    {
        self.blocked_request_observer = Some(Arc::new(observer));
        self
    }

    pub fn blocked_request_observer_arc(
        mut self,
        observer: Arc<dyn BlockedRequestObserver>,
    ) -> Self {
        self.blocked_request_observer = Some(observer);
        self
    }

    pub async fn build(self) -> Result<NetworkProxy> {
        let state = self.state.ok_or_else(|| {
            anyhow::anyhow!(
                "NetworkProxyBuilder requires a state; supply one via builder.state(...)"
            )
        })?;
        state
            .set_blocked_request_observer(self.blocked_request_observer.clone())
            .await;
        let (current_cfg, _, executor_os) = state.current_cfg_with_brokerage_provenance().await?;
        let current_cfg = state.local_binding_policy.resolved_config(&current_cfg);
        let runtime = config::resolve_runtime(&current_cfg, executor_os)?;
        let (http_addr, socks_addr) = if self.managed_by_codex {
            (runtime.http_addr, runtime.socks_addr)
        } else {
            config::clamp_bind_addrs(
                self.http_addr.unwrap_or(runtime.http_addr),
                self.socks_addr.unwrap_or(runtime.socks_addr),
                &current_cfg,
            )
        };
        Ok(NetworkProxy {
            state,
            http_addr,
            socks_addr,
            settings: Arc::new(RwLock::new(NetworkProxySettings::from_config(&current_cfg))),
            managed_proxy_routing: self.managed_proxy_routing,
            policy_decider: self.policy_decider,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct NetworkProxySettings {
    allow_local_binding: bool,
    allow_unix_sockets: Arc<[String]>,
    dangerously_allow_all_unix_sockets: bool,
}

impl NetworkProxySettings {
    fn from_config(config: &config::NetworkProxyConfig) -> Self {
        Self {
            allow_local_binding: config.allow_local_binding(),
            allow_unix_sockets: if cfg!(target_os = "windows") {
                Arc::default()
            } else {
                config.allow_unix_sockets().into()
            },
            dangerously_allow_all_unix_sockets: !cfg!(target_os = "windows")
                && config.dangerously_allow_all_unix_sockets.unwrap_or(false),
        }
    }
}

/// Portable managed-network facts needed by an operating-system sandbox.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManagedNetworkSandboxContext {
    /// Route outbound TCP from managed Linux sandbox commands through the managed SOCKS5 proxy.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub transparent_tcp: bool,
    /// Loopback proxy ports that sandboxed commands may connect to.
    #[serde(default)]
    pub loopback_ports: Vec<u16>,
    /// Whether the command may bind local sockets and exchange loopback traffic.
    #[serde(default)]
    pub allow_local_binding: bool,
    /// Unix-domain socket paths allowed by the effective managed-network policy.
    #[serde(default)]
    pub allow_unix_sockets: Vec<String>,
    /// Whether the effective policy permits connections to all Unix-domain sockets.
    #[serde(default)]
    pub dangerously_allow_all_unix_sockets: bool,
}

/// Environment-specific managed-network settings prepared for one command launch.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PreparedManagedNetwork {
    /// Complete command environment with managed proxy variables applied.
    pub env: HashMap<String, String>,
    /// Matching sandbox policy and executor-local CA grant.
    pub sandbox_context: PreparedNetworkRoute,
}

/// Sandbox inputs captured together when the proxy prepares a command environment.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PreparedNetworkRoute {
    /// Policy that can be sent to another executor.
    pub portable: ManagedNetworkSandboxContext,
    ca_bundle: CaBundleSource,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
enum CaBundleSource {
    #[default]
    None,
    ControllerEnvironment,
}

impl PreparedNetworkRoute {
    /// Controller-supplied routes carry the generated CA in the command environment.
    pub fn from_portable_context(portable: ManagedNetworkSandboxContext) -> Self {
        Self {
            portable,
            ca_bundle: CaBundleSource::ControllerEnvironment,
        }
    }

    /// Validate the CA when the sandbox grants access. A local proxy with no CA
    /// must never pick up an unrelated bundle from the command environment.
    pub fn into_sandbox_inputs(
        self,
        env: &HashMap<String, String>,
    ) -> (ManagedNetworkSandboxContext, Option<AbsolutePathBuf>) {
        let bundle = match self.ca_bundle {
            CaBundleSource::None => None,
            CaBundleSource::ControllerEnvironment => crate::certs::managed_mitm_ca_from_env(env),
        };
        (self.portable, bundle)
    }
}

impl From<ManagedNetworkSandboxContext> for PreparedNetworkRoute {
    /// Portable sandbox inputs carry no executor-local file grant.
    fn from(portable: ManagedNetworkSandboxContext) -> Self {
        Self {
            portable,
            ca_bundle: CaBundleSource::None,
        }
    }
}

#[derive(Clone)]
pub struct NetworkProxy {
    state: Arc<NetworkProxyState>,
    http_addr: SocketAddr,
    socks_addr: SocketAddr,
    settings: Arc<RwLock<NetworkProxySettings>>,
    managed_proxy_routing: ManagedProxyRouting,
    policy_decider: Option<Arc<dyn NetworkPolicyDecider>>,
}

impl std::fmt::Debug for NetworkProxy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Avoid logging internal state (config contents, derived globsets, etc.) which can be noisy
        // and may contain sensitive paths.
        f.debug_struct("NetworkProxy")
            .field("http_addr", &self.http_addr)
            .field("socks_addr", &self.socks_addr())
            .finish_non_exhaustive()
    }
}

impl PartialEq for NetworkProxy {
    fn eq(&self, other: &Self) -> bool {
        self.http_addr == other.http_addr
            && self.socks_addr() == other.socks_addr()
            && self.managed_proxy_routing == other.managed_proxy_routing
            && self.settings() == other.settings()
    }
}

impl Eq for NetworkProxy {}

pub const PROXY_URL_ENV_KEYS: &[&str] = &[
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "WS_PROXY",
    "WSS_PROXY",
    "ALL_PROXY",
    "FTP_PROXY",
    "YARN_HTTP_PROXY",
    "YARN_HTTPS_PROXY",
    "NPM_CONFIG_HTTP_PROXY",
    "NPM_CONFIG_HTTPS_PROXY",
    "NPM_CONFIG_PROXY",
    "BUNDLE_HTTP_PROXY",
    "BUNDLE_HTTPS_PROXY",
    "PIP_PROXY",
    "DOCKER_HTTP_PROXY",
    "DOCKER_HTTPS_PROXY",
];

pub const ALL_PROXY_ENV_KEYS: &[&str] = &["ALL_PROXY", "all_proxy"];
pub const PROXY_ACTIVE_ENV_KEY: &str = "CODEX_NETWORK_PROXY_ACTIVE";
pub const ALLOW_LOCAL_BINDING_ENV_KEY: &str = "CODEX_NETWORK_ALLOW_LOCAL_BINDING";
// Internal wire format shared with windows-sandbox-rs/src/setup.rs. The value is a
// comma-separated, sorted list of non-zero loopback proxy ports used only when computing the
// Windows offline sandbox setup marker.
#[cfg(target_os = "windows")]
const WINDOWS_SANDBOX_PROXY_PORTS_ENV_KEY: &str = "CODEX_WINDOWS_SANDBOX_PROXY_PORTS";
const ELECTRON_GET_USE_PROXY_ENV_KEY: &str = "ELECTRON_GET_USE_PROXY";
const NODE_USE_ENV_PROXY_ENV_KEY: &str = "NODE_USE_ENV_PROXY";
#[cfg(target_os = "macos")]
const GIT_SSH_COMMAND_ENV_KEY: &str = "GIT_SSH_COMMAND";
pub const PROXY_ENV_KEYS: &[&str] = &[
    PROXY_ACTIVE_ENV_KEY,
    CREDENTIAL_BROKER_ACTIVE_ENV_KEY,
    BROKERED_CREDENTIALS_ENV_KEY,
    ALLOW_LOCAL_BINDING_ENV_KEY,
    #[cfg(target_os = "windows")]
    WINDOWS_SANDBOX_PROXY_PORTS_ENV_KEY,
    PROXY_ATTRIBUTION_TOKEN_ENV_KEY,
    ELECTRON_GET_USE_PROXY_ENV_KEY,
    NODE_USE_ENV_PROXY_ENV_KEY,
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "http_proxy",
    "https_proxy",
    "YARN_HTTP_PROXY",
    "YARN_HTTPS_PROXY",
    "npm_config_http_proxy",
    "npm_config_https_proxy",
    "npm_config_proxy",
    "NPM_CONFIG_HTTP_PROXY",
    "NPM_CONFIG_HTTPS_PROXY",
    "NPM_CONFIG_PROXY",
    "BUNDLE_HTTP_PROXY",
    "BUNDLE_HTTPS_PROXY",
    "PIP_PROXY",
    "DOCKER_HTTP_PROXY",
    "DOCKER_HTTPS_PROXY",
    "WS_PROXY",
    "WSS_PROXY",
    "ws_proxy",
    "wss_proxy",
    "NO_PROXY",
    "no_proxy",
    "npm_config_noproxy",
    "NPM_CONFIG_NOPROXY",
    "YARN_NO_PROXY",
    "BUNDLE_NO_PROXY",
    "ALL_PROXY",
    "all_proxy",
    "FTP_PROXY",
    "ftp_proxy",
];

pub fn is_managed_proxy_env_var(key: &str, value: &str) -> bool {
    if PROXY_ENV_KEYS.contains(&key) {
        return true;
    }
    if key == crate::aws_sigv4::AWS_CA_BUNDLE
        || crate::certs::CUSTOM_CA_ENV_KEYS.contains(&key)
        || crate::certs::CHILD_ONLY_CA_ENV_KEYS.contains(&key)
    {
        return crate::certs::is_managed_mitm_ca_trust_bundle_path(value);
    }
    #[cfg(target_os = "macos")]
    {
        key == PROXY_GIT_SSH_COMMAND_ENV_KEY
            && value.starts_with(CODEX_PROXY_GIT_SSH_COMMAND_MARKER)
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

pub fn strip_managed_proxy_env(env: &mut HashMap<String, String>) {
    let brokered_credential_dummy_env_keys =
        crate::credential_broker::marked_credential_dummy_env_keys(env);
    env.retain(|key, value| {
        !brokered_credential_dummy_env_keys.contains(key) && !is_managed_proxy_env_var(key, value)
    });
}

#[cfg(target_os = "macos")]
pub const PROXY_GIT_SSH_COMMAND_ENV_KEY: &str = GIT_SSH_COMMAND_ENV_KEY;

pub const NO_PROXY_ENV_KEYS: &[&str] = &[
    "NO_PROXY",
    "no_proxy",
    "npm_config_noproxy",
    "NPM_CONFIG_NOPROXY",
    "BUNDLE_NO_PROXY",
];

pub const DEFAULT_NO_PROXY_VALUE: &str = concat!(
    "localhost,127.0.0.1,::1,",
    "10.0.0.0/8,",
    "172.16.0.0/12,",
    "192.168.0.0/16"
);

#[cfg(target_os = "macos")]
pub const CODEX_PROXY_GIT_SSH_COMMAND_MARKER: &str = "CODEX_PROXY_GIT_SSH_COMMAND=1 ";

pub fn proxy_url_env_value<'a>(
    env: &'a HashMap<String, String>,
    canonical_key: &str,
) -> Option<&'a str> {
    if let Some(value) = env.get(canonical_key) {
        return Some(value.as_str());
    }
    let lower_key = canonical_key.to_ascii_lowercase();
    env.get(lower_key.as_str()).map(String::as_str)
}

pub fn has_proxy_url_env_vars(env: &HashMap<String, String>) -> bool {
    PROXY_URL_ENV_KEYS
        .iter()
        .any(|key| proxy_url_env_value(env, key).is_some_and(|value| !value.trim().is_empty()))
}

impl NetworkProxy {
    pub fn builder() -> NetworkProxyBuilder {
        NetworkProxyBuilder::default()
    }

    #[tracing::instrument(skip_all)]
    pub async fn start_managed(
        _state: NetworkProxyState,
        _routing: ManagedProxyRouting,
        _policy_decider: Option<Arc<dyn NetworkPolicyDecider>>,
        _blocked_request_observer: Option<Arc<dyn BlockedRequestObserver>>,
    ) -> Result<(Self, NetworkProxyHandle)> {
        Err(managed_proxy_unsupported().into())
    }

    pub fn http_addr(&self) -> SocketAddr {
        self.http_addr
    }

    pub fn managed_proxy_routing(&self) -> ManagedProxyRouting {
        self.managed_proxy_routing
    }

    pub fn socks_addr(&self) -> SocketAddr {
        self.socks_addr
    }

    #[cfg(target_os = "windows")]
    pub fn network_proxy_restricting_sid(&self, _environment_id: Option<&str>) -> Option<String> {
        None
    }

    pub async fn current_cfg(&self) -> Result<config::NetworkProxyConfig> {
        self.state.current_cfg().await
    }

    /// Selects cached credentials for the startup environment without changing listeners or policy.
    /// Restore any existing placeholders before binding, then prepare the environment for execution.
    pub async fn bind_credential_broker_environment(
        &self,
        credential_brokers: &crate::RemoteCredentialBrokerCache,
        environment: &HashMap<String, String>,
    ) -> Result<()> {
        self.state
            .bind_credential_broker_environment(credential_brokers, environment)
            .await
    }

    /// Revision of credential configuration, excluding ordinary network policy changes.
    pub fn credential_broker_config_revision(&self) -> u64 {
        self.state.credential_broker_config_revision()
    }

    /// Captures the static inputs needed to launch a matching executor-local proxy.
    /// Credential masking requires an explicit caller opt-in and a capable executor.
    pub async fn remote_launch_config(
        &self,
        local_binding_policy: crate::LocalBindingPolicy,
        credential_masking: RemoteCredentialMasking,
    ) -> Result<crate::RemoteNetworkProxyLaunchConfig> {
        let (mut config, brokerage_created_default_allowlist, _) =
            self.state.current_cfg_with_brokerage_provenance().await?;
        let credential_masking = config.enabled
            && config.credential_broker
            && match credential_masking {
                RemoteCredentialMasking::Disabled => false,
                RemoteCredentialMasking::BuiltInOnly => config.credential_providers.is_empty(),
                RemoteCredentialMasking::WithConfiguredProviders => true,
            };
        anyhow::ensure!(
            !credential_masking
                || (!config.dangerously_allow_plaintext_credential_injection
                    && config.mitm_hooks.is_empty()
                    && config.mitm_ca.is_none()),
            "executor credential masking does not support plaintext injection, MITM hooks, or external CAs"
        );
        // Legacy controller-only brokerage must not enable a remote proxy by itself.
        let mut broker_only_config = config::NetworkProxyConfig {
            enabled: config.enabled,
            allow_local_binding: config.allow_local_binding.filter(|binding| !binding),
            credential_providers: config.credential_providers.clone(),
            credential_broker_openai_host: config.credential_broker_openai_host.clone(),
            credential_broker_context: config.credential_broker_context.clone(),
            dangerously_allow_plaintext_credential_injection: config
                .dangerously_allow_plaintext_credential_injection,
            ..config::NetworkProxyConfig::default()
        };
        broker_only_config.set_credential_broker_enabled(/*enabled*/ true);
        broker_only_config.set_allowed_domains(vec!["*".to_string()]);
        // Omission and explicit false have the same effective broker-only permissions.
        if !config.dangerously_allow_all_unix_sockets.unwrap_or(false) {
            broker_only_config.dangerously_allow_all_unix_sockets =
                config.dangerously_allow_all_unix_sockets;
        }
        if config
            .unix_sockets
            .as_ref()
            .is_some_and(|sockets| sockets.entries.is_empty())
        {
            broker_only_config
                .unix_sockets
                .clone_from(&config.unix_sockets);
        }
        let broker_only = brokerage_created_default_allowlist && config == broker_only_config;

        let environment_policy: Option<&crate::EnvironmentNetworkPolicy> = None;
        if config.credential_broker {
            config.enabled &= !broker_only || credential_masking;
            config.credential_broker = false;
            config.dangerously_allow_plaintext_credential_injection = false;
            if config.mitm && config.mitm_hooks.is_empty() && config.mitm_ca.is_none() {
                config.mitm = false;
            }
        }
        if let Some(policy) = environment_policy {
            crate::apply_environment_policy(policy, &mut config);
        }
        config.allow_local_binding = Some(local_binding_policy.resolve(&config));
        anyhow::ensure!(
            environment_policy.is_none() || config.enabled,
            "environment network policy requires an enabled executor proxy"
        );
        anyhow::ensure!(
            !config.enabled
                || local_binding_policy != crate::LocalBindingPolicy::RequireTrue
                || config.allow_local_binding(),
            "MXC cannot enforce allow_local_binding=false: native host-loopback access is bidirectional; use true or a different sandbox backend"
        );
        let mut proxy = crate::RemoteNetworkProxyConfig::from_effective_config(&config)?;
        if credential_masking {
            proxy.enable_credential_masking(config.credential_providers);
        }
        tracing::debug!(network_config = ?proxy, "resolved remote execution network configuration");
        let (environment_id, execution_id): (Option<String>, Option<String>) = (None, None);
        Ok(crate::RemoteNetworkProxyLaunchConfig {
            proxy,
            audit_metadata: self.state.audit_metadata().clone(),
            environment_id,
            execution_id,
            policy_decision_timeout_ms: None,
        })
    }

    /// Returns the policy decider with executor local-binding policy and trusted attribution.
    pub fn remote_policy_decider(
        &self,
        _allow_local_binding: bool,
    ) -> Option<Arc<dyn NetworkPolicyDecider>> {
        None
    }

    pub async fn wait_for_remote_policy_deciders(&self) {}

    pub fn for_execution(
        &self,
        _environment_id: &str,
        _execution_id: &str,
        _attribution_token: String,
        _environment_policy: Option<crate::EnvironmentNetworkPolicy>,
        _fallback_policy_decider: Option<Arc<dyn NetworkPolicyDecider>>,
    ) -> Result<Self> {
        Ok(self.clone())
    }

    pub async fn add_allowed_domain(&self, host: &str) -> Result<()> {
        self.state.add_allowed_domain(host).await
    }

    pub async fn add_denied_domain(&self, host: &str) -> Result<()> {
        self.state.add_denied_domain(host).await
    }

    pub fn allow_local_binding(&self) -> bool {
        self.settings().allow_local_binding
    }

    pub fn allow_unix_sockets(&self) -> Arc<[String]> {
        self.settings().allow_unix_sockets
    }

    pub fn dangerously_allow_all_unix_sockets(&self) -> bool {
        self.settings().dangerously_allow_all_unix_sockets
    }

    pub fn apply_to_env(&self, _env: &mut HashMap<String, String>) -> std::io::Result<()> {
        Err(managed_proxy_unsupported())
    }

    pub fn apply_to_env_for_snapshot(
        &self,
        env: &mut HashMap<String, String>,
    ) -> std::io::Result<()> {
        self.apply_to_env(env)
    }

    /// Checks a captured alias against registered child values, including scope-specific dummies
    /// and credentials restored for direct destinations. This does not authorize new destinations.
    pub fn child_credential_alias_matches(
        &self,
        key: &str,
        value: &str,
        snapshot_value: &str,
        environment_id: Option<&str>,
    ) -> bool {
        self.state
            .child_credential_alias_matches(key, value, snapshot_value, environment_id)
    }

    /// Restores known dummy credentials before a child intentionally leaves managed networking.
    pub fn restore_brokered_credentials(
        &self,
        env: &mut HashMap<String, String>,
        command: &mut [String],
    ) {
        self.state.restore_child_credentials(env, command);
    }

    /// Restores real credentials and removes brokerage markers for a child that cannot safely
    /// consume brokered credentials while remaining on the managed network.
    pub fn restore_and_disable_brokered_credentials(
        &self,
        env: &mut HashMap<String, String>,
        command: &mut [String],
    ) {
        self.state
            .restore_and_disable_child_credentials(env, command);
    }

    /// Replaces allowed credentials and removes credentials excluded from the environment.
    pub fn virtualize_brokered_text(
        &self,
        text: &mut String,
        env: &HashMap<String, String>,
    ) -> bool {
        self.state.virtualize_brokered_text(text, env)
    }

    /// Applies the selected failure mode to recognized credentials left unmasked after preparation.
    pub fn handle_unmasked_credentials(
        &self,
        env: &mut HashMap<String, String>,
        mode: crate::CredentialMaskingFailureMode,
    ) -> anyhow::Result<()> {
        self.state.handle_unmasked_credentials(env, mode)
    }

    /// Returns trusted provider metadata and active bindings for a child environment.
    pub fn credential_broker_environment(
        &self,
        env: &HashMap<String, String>,
    ) -> crate::CredentialBrokerEnvironment {
        self.state.credential_broker_environment(env)
    }

    /// Returns provider context for the dummy credentials contained in trusted text.
    pub fn credential_broker_environment_for_text(
        &self,
        text: &str,
        env: &HashMap<String, String>,
    ) -> crate::CredentialBrokerEnvironment {
        self.state.credential_broker_environment_for_text(text, env)
    }

    /// Checks whether a registered provider source occurs in trusted captured text.
    pub fn credential_broker_source_matches_text(
        &self,
        source: &str,
        source_value: &str,
        text: &str,
    ) -> bool {
        self.state
            .credential_broker_source_matches_text(source, source_value, text)
    }

    /// Checks whether recognized credentials originate from permitted provider variables.
    pub fn credential_broker_sources_allowed(
        &self,
        value: &str,
        virtualized: &str,
        source_env: &HashMap<String, String>,
        is_allowed: impl Fn(&str) -> bool,
    ) -> bool {
        self.state
            .credential_broker_sources_allowed(value, virtualized, source_env, is_allowed)
    }

    /// Restores known dummy credentials in trusted text captured for fail-open execution.
    pub fn restore_brokered_text(&self, text: &mut String) -> bool {
        self.state.restore_brokered_text(text)
    }

    pub fn apply_to_env_for_environment(
        &self,
        env: &mut HashMap<String, String>,
        _environment_id: &str,
    ) -> Result<()> {
        self.apply_to_env(env).map_err(Into::into)
    }

    pub fn apply_to_env_for_optional_environment(
        &self,
        env: &mut HashMap<String, String>,
        _environment_id: Option<&str>,
    ) -> Result<()> {
        self.apply_to_env(env).map_err(Into::into)
    }

    pub fn prepare_for_optional_environment(
        &self,
        _env: HashMap<String, String>,
        _environment_id: Option<&str>,
    ) -> Result<PreparedManagedNetwork> {
        Err(managed_proxy_unsupported().into())
    }

    pub fn prepare_for_remote_environment(
        &self,
        env: HashMap<String, String>,
        environment_id: &str,
    ) -> Result<PreparedManagedNetwork> {
        self.prepare_for_optional_environment(env, Some(environment_id))
    }

    /// Verifies that an in-place reload preserves the running proxy's listeners.
    pub fn validate_config_update(
        current_cfg: &config::NetworkProxyConfig,
        next: &config::NetworkProxyConfig,
    ) -> Result<()> {
        anyhow::ensure!(
            next.enabled == current_cfg.enabled,
            "cannot update network.enabled on a running proxy"
        );
        anyhow::ensure!(
            next.proxy_url == current_cfg.proxy_url,
            "cannot update network.proxy_url on a running proxy"
        );
        anyhow::ensure!(
            next.socks_url == current_cfg.socks_url,
            "cannot update network.socks_url on a running proxy"
        );
        anyhow::ensure!(
            next.enable_socks5 == current_cfg.enable_socks5,
            "cannot update network.enable_socks5 on a running proxy"
        );
        anyhow::ensure!(
            next.enable_socks5_udp == current_cfg.enable_socks5_udp,
            "cannot update network.enable_socks5_udp on a running proxy"
        );
        Ok(())
    }

    pub async fn replace_config_state(&self, new_state: ConfigState) -> Result<()> {
        let current_cfg = self.state.current_cfg().await?;
        Self::validate_config_update(&current_cfg, &new_state.config)?;
        let config = self
            .state
            .local_binding_policy
            .resolved_config(&new_state.config);
        let settings = NetworkProxySettings::from_config(&config);
        self.state.replace_config_state(new_state).await?;
        let mut guard = self
            .settings
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = settings;
        Ok(())
    }

    fn settings(&self) -> NetworkProxySettings {
        self.settings
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    #[tracing::instrument(skip_all)]
    pub async fn run(&self) -> Result<NetworkProxyHandle> {
        Err(managed_proxy_unsupported().into())
    }
}

/// The lifetime of a running network proxy. No handle is issued in ASM.
pub struct NetworkProxyHandle(std::convert::Infallible);

impl NetworkProxyHandle {
    pub fn proxy(&self) -> Option<&NetworkProxy> {
        match self.0 {}
    }

    pub async fn wait(self) -> Result<()> {
        match self.0 {}
    }

    pub async fn shutdown(self) -> Result<()> {
        match self.0 {}
    }
}

pub fn managed_proxy_unsupported() -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "managed network proxy runtime is not supported in SEN",
    )
}
