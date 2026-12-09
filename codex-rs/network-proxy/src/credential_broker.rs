use std::borrow::Cow;
use std::collections::HashMap;

use anyhow::Context;
use anyhow::bail;
use anyhow::ensure;
use http::HeaderName;
use regex::RegexBuilder;
use regex_syntax::hir::Hir;
use regex_syntax::hir::HirKind;
use url::Url;

use crate::NetworkProxy;
use crate::NetworkProxyConfig;
use crate::PreparedManagedNetwork;
use crate::domain_matcher::normalize_host;
use crate::policy::Host;
use crate::policy::is_loopback_host;

pub use codex_network_policy_types::CredentialAuthMethod;
pub use codex_network_policy_types::CredentialProviderConfig;

pub const CREDENTIAL_BROKER_ACTIVE_ENV_KEY: &str = "CODEX_NETWORK_PROXY_CREDENTIAL_BROKER_ACTIVE";
pub(crate) const BROKERED_CREDENTIALS_ENV_KEY: &str = "CODEX_NETWORK_PROXY_BROKERED_CREDENTIALS";
const MAX_REGEX_BYTES: usize = 2048;
const MAX_REGEX_REPEAT: u32 = 64;
const BUILTIN_CREDENTIAL_PROVIDER_ENV_KEYS: &[&str] = &[
    "GH_TOKEN",
    "GITHUB_TOKEN",
    "GH_ENTERPRISE_TOKEN",
    "GITHUB_ENTERPRISE_TOKEN",
    "GH_HOST",
    "OPENAI_API_KEY",
    "OPENAI_BASE_URL",
];

pub(crate) fn env_value<'a>(env: &'a HashMap<String, String>, key: &str) -> Option<&'a str> {
    env.get(key).map(String::as_str)
}

fn valid_environment_key(key: &str) -> bool {
    let mut chars = key.chars();
    chars
        .next()
        .is_some_and(|character| character == '_' || character.is_ascii_alphabetic())
        && chars.all(|character| character == '_' || character.is_ascii_alphanumeric())
}

fn auth_methods(config: &CredentialProviderConfig) -> &[CredentialAuthMethod] {
    if config.auth.is_empty() {
        &[CredentialAuthMethod::Bearer]
    } else {
        &config.auth
    }
}

fn validate_destination(value: &str) -> anyhow::Result<()> {
    let value = value.trim();
    let (explicit_scheme, authority) = value
        .split_once("://")
        .map_or((None, value), |(scheme, authority)| {
            (Some(scheme), authority)
        });
    let (wildcard, authority) = authority
        .strip_prefix("*.")
        .map_or((false, authority), |suffix| (true, suffix));
    let authority = if wildcard {
        format!("wildcard.{authority}")
    } else {
        authority.to_string()
    };
    let url = Url::parse(&format!("https://{authority}"))?;
    ensure!(
        url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "credential destination cannot include user information, a query, or a fragment"
    );
    let host = url
        .host_str()
        .context("credential destination has no hostname")?;
    let host = if wildcard {
        host.strip_prefix("wildcard.")
            .context("credential destination has an invalid wildcard")?
    } else {
        host
    };
    let host = normalize_host(host);
    ensure!(
        !host.is_empty() && !host.contains('*') && !host.contains('/'),
        "credential destination must have an exact hostname or scoped wildcard"
    );
    let loopback = !wildcard && is_loopback_host(&Host::parse(&host)?);
    match explicit_scheme {
        None => {}
        Some(scheme) if scheme.eq_ignore_ascii_case("https") => {}
        Some(scheme) if scheme.eq_ignore_ascii_case("http") && loopback => {}
        Some(_) => {
            bail!("credential destination must use HTTPS unless it targets loopback over HTTP")
        }
    }
    Ok(())
}

pub fn validate_credential_provider(
    id: &str,
    config: &CredentialProviderConfig,
) -> anyhow::Result<()> {
    ensure!(!id.is_empty(), "credential provider name must not be empty");
    ensure!(
        !config.env.is_empty(),
        "credential provider `{id}` has no environment keys"
    );
    ensure!(
        !config.patterns.is_empty(),
        "credential provider `{id}` has no credential patterns"
    );
    ensure!(
        !config.url_prefixes.is_empty() || config.url_prefix_from_env.is_some(),
        "credential provider `{id}` has no destination URL prefixes"
    );
    ensure!(
        config.env.iter().all(|key| valid_environment_key(key)),
        "credential provider `{id}` has an invalid environment key"
    );
    ensure!(
        !config
            .env
            .iter()
            .any(|key| is_credential_broker_provider_env_key(key)),
        "credential provider `{id}` overlaps a built-in credential source"
    );
    if let Some(key) = config.url_prefix_from_env.as_deref() {
        ensure!(
            valid_environment_key(key)
                && !config.env.iter().any(|source| {
                    source.as_str() == key || cfg!(windows) && source.eq_ignore_ascii_case(key)
                }),
            "credential provider `{id}` has an invalid host environment key"
        );
    }
    for destination in &config.url_prefixes {
        validate_destination(destination)
            .with_context(|| format!("invalid destination for credential provider `{id}`"))?;
    }
    let methods = auth_methods(config);
    let header = config
        .header
        .as_deref()
        .map(|header| HeaderName::from_bytes(header.as_bytes()))
        .transpose()
        .with_context(|| format!("invalid header for credential provider `{id}`"))?;
    ensure!(
        methods.contains(&CredentialAuthMethod::Header) == header.is_some(),
        "credential provider `{id}` requires a header name exactly when using header authentication"
    );
    ensure!(
        config.prefix.is_none() || header.is_some(),
        "credential provider `{id}` requires header authentication to use a header prefix"
    );
    for pattern in &config.patterns {
        ensure!(
            pattern.len() <= MAX_REGEX_BYTES,
            "invalid credential pattern for provider `{id}`: credential pattern exceeds {MAX_REGEX_BYTES} bytes"
        );
        let parsed = regex_syntax::parse(pattern)
            .with_context(|| format!("invalid credential pattern for provider `{id}`"))?;
        let min_len = parsed.properties().minimum_len();
        ensure!(
            min_len.is_some_and(|length| length > 0),
            "invalid credential pattern for provider `{id}`: credential pattern must not match an empty value"
        );
        ensure!(
            credential_pattern_capacity(&parsed) <= MAX_REGEX_BYTES,
            "invalid credential pattern for provider `{id}`: credential pattern must match bounded UTF-8 values"
        );
        let compiled = RegexBuilder::new(pattern)
            .size_limit(1 << 20)
            .dfa_size_limit(1 << 20)
            .build()
            .with_context(|| format!("invalid credential pattern for provider `{id}`"))?;
        ensure!(
            !compiled.is_match(""),
            "invalid credential pattern for provider `{id}`: credential pattern must not match an empty value"
        );
    }
    Ok(())
}

fn credential_pattern_capacity(pattern: &Hir) -> usize {
    if let Some(length) = pattern.properties().maximum_len() {
        return length;
    }
    match pattern.kind() {
        HirKind::Repetition(repetition) => {
            // The former generator allowed this many repeats beyond the minimum.
            let max = repetition
                .max
                .unwrap_or_else(|| repetition.min.saturating_add(MAX_REGEX_REPEAT));
            credential_pattern_capacity(&repetition.sub).saturating_mul(max as usize)
        }
        HirKind::Capture(capture) => credential_pattern_capacity(&capture.sub),
        HirKind::Concat(parts) => parts
            .iter()
            .map(credential_pattern_capacity)
            .fold(0, usize::saturating_add),
        HirKind::Alternation(parts) => parts
            .iter()
            .map(credential_pattern_capacity)
            .max()
            .unwrap_or(0),
        HirKind::Empty | HirKind::Literal(_) | HirKind::Look(_) | HirKind::Class(_) => 0,
    }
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

pub fn is_credential_broker_provider_env_key(key: &str) -> bool {
    BUILTIN_CREDENTIAL_PROVIDER_ENV_KEYS
        .iter()
        .any(|candidate| {
            if cfg!(windows) {
                key.eq_ignore_ascii_case(candidate)
            } else {
                key == *candidate
            }
        })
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
