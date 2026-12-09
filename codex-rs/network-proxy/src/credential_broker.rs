use std::borrow::Cow;
use std::collections::HashMap;

use crate::NetworkProxy;
use crate::NetworkProxyConfig;
use crate::PreparedManagedNetwork;

pub use codex_network_policy_types::CredentialAuthMethod;
pub use codex_network_policy_types::CredentialProviderConfig;

pub const CREDENTIAL_BROKER_ACTIVE_ENV_KEY: &str = "CODEX_NETWORK_PROXY_CREDENTIAL_BROKER_ACTIVE";
pub(crate) const BROKERED_CREDENTIALS_ENV_KEY: &str = "CODEX_NETWORK_PROXY_BROKERED_CREDENTIALS";

pub(crate) fn env_value<'a>(env: &'a HashMap<String, String>, key: &str) -> Option<&'a str> {
    env.get(key).map(String::as_str)
}

pub fn validate_credential_provider(
    id: &str,
    _config: &CredentialProviderConfig,
) -> anyhow::Result<()> {
    anyhow::ensure!(
        !id.trim().is_empty(),
        "credential provider id must not be empty"
    );
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CredentialMaskingFailureMode {
    Warn,
    Deny,
    Error,
}

#[derive(Clone, Copy)]
pub enum ShellStartupCredentials {
    ProtectedSnapshot,
    MaskedCommand,
    UnmaskedCommand,
}

impl ShellStartupCredentials {
    pub fn supports_snapshot(
        argv: &[String],
        arg0: Option<&str>,
        shell_name: &str,
        shell_path: &str,
    ) -> bool {
        cfg!(any(target_os = "linux", target_os = "macos"))
            && arg0.is_none()
            && shell_name == "zsh"
            && matches!(argv, [program, flag, _] if program == shell_path && flag == "-lc"
                && std::path::Path::new(program).file_name().is_some_and(|name| name == "zsh"))
    }

    pub fn for_command(
        argv: &[String],
        arg0: Option<&str>,
        snapshot_shell: Option<(&str, &str)>,
        env: &HashMap<String, String>,
    ) -> Self {
        if let Some((name, path)) = snapshot_shell {
            if Self::supports_snapshot(argv, arg0, name, path) {
                return Self::ProtectedSnapshot;
            }
        } else if cfg!(any(target_os = "linux", target_os = "macos"))
            && arg0.is_none()
            && matches!(argv, [program, flag, _] if std::path::Path::new(program).file_name().is_some_and(|name| name == "bash") && flag == "-c")
            && !["BASH_ENV", "ENV", "SSH_CLIENT", "SSH2_CLIENT"]
                .iter()
                .any(|key| env.contains_key(*key))
        {
            return Self::MaskedCommand;
        }
        Self::UnmaskedCommand
    }

    pub fn apply(
        self,
        _proxy: &NetworkProxy,
        _env: &mut HashMap<String, String>,
    ) -> anyhow::Result<()> {
        Ok(())
    }
}

#[derive(Clone, Default, Eq, PartialEq)]
pub struct CredentialBrokerContext(HashMap<String, String>);

impl From<HashMap<String, String>> for CredentialBrokerContext {
    fn from(env: HashMap<String, String>) -> Self {
        Self(env)
    }
}

impl std::fmt::Debug for CredentialBrokerContext {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("CredentialBrokerContext(<redacted>)")
    }
}

impl CredentialBrokerContext {
    pub(crate) fn capture(_config: &NetworkProxyConfig, _env: &HashMap<String, String>) -> Self {
        Self::default()
    }

    pub fn prepare_child_environment(
        self,
        proxy: &NetworkProxy,
        env: HashMap<String, String>,
        environment_id: Option<&str>,
    ) -> anyhow::Result<PreparedManagedNetwork> {
        proxy.prepare_for_optional_environment(env, environment_id)
    }

    pub fn with_fallbacks<'a>(
        &self,
        env: &'a HashMap<String, String>,
    ) -> Cow<'a, HashMap<String, String>> {
        if self.0.is_empty() {
            return Cow::Borrowed(env);
        }
        let mut out = env.clone();
        for (k, v) in &self.0 {
            out.entry(k.clone()).or_insert_with(|| v.clone());
        }
        Cow::Owned(out)
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CredentialBrokerEnvironment {
    pub credential_keys: Vec<String>,
    pub binding_keys: Vec<String>,
    pub context_keys: Vec<String>,
    pub provider_keys: Vec<String>,
    pub provider_context_keys: Vec<String>,
    pub configured_provider_context_keys: Vec<String>,
}

pub fn brokered_credential_dummy_env_keys(_env: &HashMap<String, String>) -> Vec<String> {
    Vec::new()
}

pub fn brokered_credential_marker_env_keys(_env: &HashMap<String, String>) -> Vec<String> {
    Vec::new()
}

pub fn brokered_credential_value_env_keys(_env: &HashMap<String, String>) -> Vec<String> {
    Vec::new()
}

pub fn brokered_credential_binding_env_keys(
    _config: &NetworkProxyConfig,
    _env: &HashMap<String, String>,
) -> Vec<String> {
    Vec::new()
}

pub fn credential_broker_provider_context_env_keys() -> impl Iterator<Item = &'static str> {
    std::iter::empty()
}

pub fn credential_broker_provider_sources_allowed(
    _config: &NetworkProxyConfig,
    _value: &str,
    _virtualized: &str,
    _source_env: &HashMap<String, String>,
    _is_allowed: impl Fn(&str) -> bool,
) -> bool {
    false
}

pub fn is_credential_broker_provider_env_key(_key: &str) -> bool {
    false
}

pub fn brokered_credential_env_keys(
    _env: &HashMap<String, String>,
) -> impl Iterator<Item = &'static str> {
    std::iter::empty()
}

pub(crate) fn marked_credential_dummy_env_keys(_env: &HashMap<String, String>) -> Vec<String> {
    Vec::new()
}

#[derive(Clone, Default)]
pub(crate) struct CredentialBroker;

impl CredentialBroker {
    pub(crate) fn new(_enabled: bool) -> Self {
        Self
    }

    pub(crate) fn configure(&self, _config: &NetworkProxyConfig) {}

    pub(crate) fn config_revision(&self) -> u64 {
        0
    }

    pub(crate) fn discover_parent_credentials_for_environment(
        &self,
        _parent_env: &HashMap<String, String>,
        _child_env: &HashMap<String, String>,
        _environment_id: Option<&str>,
    ) {
    }

    pub(crate) fn virtualize_child_env_for_environment(
        &self,
        _env: &mut HashMap<String, String>,
        _environment_id: Option<&str>,
    ) {
    }

    pub(crate) fn restore_child_env(
        &self,
        _env: &mut HashMap<String, String>,
        _command: &mut [String],
    ) {
    }

    pub(crate) fn child_alias_matches(
        &self,
        _key: &str,
        _value: &str,
        _snapshot_value: &str,
        _environment_id: Option<&str>,
    ) -> bool {
        false
    }

    pub(crate) fn restore_and_disable_child_env(
        &self,
        _env: &mut HashMap<String, String>,
        _command: &mut [String],
    ) {
    }

    pub(crate) fn virtualize_text(
        &self,
        _text: &mut String,
        _env: &HashMap<String, String>,
    ) -> bool {
        false
    }

    pub(crate) fn handle_unmasked_credentials(
        &self,
        _env: &mut HashMap<String, String>,
        _mode: CredentialMaskingFailureMode,
    ) -> anyhow::Result<()> {
        Ok(())
    }

    pub(crate) fn environment(
        &self,
        _env: &HashMap<String, String>,
    ) -> CredentialBrokerEnvironment {
        CredentialBrokerEnvironment::default()
    }

    pub(crate) fn environment_for_text(
        &self,
        _text: &str,
        _env: &HashMap<String, String>,
    ) -> CredentialBrokerEnvironment {
        CredentialBrokerEnvironment::default()
    }

    pub(crate) fn source_matches_text(
        &self,
        _source_key: &str,
        _source_value: &str,
        _text: &str,
    ) -> bool {
        false
    }

    pub(crate) fn provider_sources_allowed(
        &self,
        _value: &str,
        _virtualized: &str,
        _source_env: &HashMap<String, String>,
        _is_allowed: impl Fn(&str) -> bool,
    ) -> bool {
        false
    }

    pub(crate) fn restore_text(&self, _text: &mut String) -> bool {
        false
    }

    pub(crate) fn inject_request_headers_for_environment(
        &self,
        _host: &str,
        _headers: &mut http::HeaderMap,
        _environment_id: Option<&str>,
    ) {
    }
}
