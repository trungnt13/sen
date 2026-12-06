//! Loads executor startup configuration and remote authentication without changing CLI policy.

use anyhow::Context;
use codex_cloud_config::bind_bootstrap_auth;
use codex_cloud_config::chatgpt_config_bundle_loader;
use codex_cloud_config::managed_config_bundle_loader_for_auth;
use codex_config::ConfigLoadOptions;
use codex_config::LoaderOverrides;
use codex_config::startup::destination_policy;
use codex_config::startup::http_client_factory;
use codex_config::startup::load_config_toml_with_layer_stack;
use codex_config::startup_features::resolve_startup_features;
use codex_config::types::OtelConfig;
use codex_features::Feature;
use codex_http_client::HttpClientFactory;
use codex_http_client::NetworkPolicyController;
use codex_login::AuthConfig;
use codex_login::AuthManager;
use codex_login::AuthRouteConfig;
use codex_login::CodexAuth;
use codex_login::read_codex_access_token_from_env;
use codex_login::startup::auth_config_for_startup;
use codex_login::startup::bootstrap_auth_config;
use codex_protocol::auth::AuthMode;
use codex_utils_absolute_path::AbsolutePathBuf;
use codex_utils_cli::CliConfigOverrides;
use codex_utils_home_dir::find_codex_home;
use std::io::BufRead;
use std::io::Read;
use std::sync::Arc;

use crate::exec_server_auth;

const REMOTE_AUTH_MODES: &[AuthMode] = &[
    AuthMode::ApiKey,
    AuthMode::Chatgpt,
    AuthMode::ChatgptAuthTokens,
    AuthMode::PersonalAccessToken,
];

pub(super) fn read_chatgpt_stdin_auth(account_id: Option<String>) -> anyhow::Result<CodexAuth> {
    const MAX_FRAME_BYTES: u64 = 64 * 1024;
    let stdin = codex_exec_server::credential_stdin()?;
    #[cfg(unix)]
    {
        use std::os::fd::AsFd;
        use std::os::unix::fs::FileTypeExt;
        let kind = std::fs::File::from(stdin.as_fd().try_clone_to_owned()?)
            .metadata()?
            .file_type();
        anyhow::ensure!(
            kind.is_fifo() || kind.is_socket(),
            "ChatGPT token stdin must be a pipe or socket"
        );
    }
    #[cfg(not(unix))]
    anyhow::ensure!(
        !std::io::IsTerminal::is_terminal(&stdin),
        "ChatGPT token stdin must be piped"
    );

    // The launcher keeps the pipe open for --exit-on-stdin-close after this line.
    let mut line = String::new();
    stdin.lock().take(MAX_FRAME_BYTES).read_line(&mut line)?;
    chatgpt_auth_from_line(&line, account_id)
}

fn chatgpt_auth_from_line(line: &str, account_id: Option<String>) -> anyhow::Result<CodexAuth> {
    let token = line
        .strip_suffix('\n')
        .context("expected a bounded, newline-terminated ChatGPT access token")?;
    let token = token.strip_suffix('\r').unwrap_or(token);
    anyhow::ensure!(
        !token.is_empty() && token.bytes().all(|b| b.is_ascii_graphic()),
        "invalid ChatGPT access token"
    );
    let claimed_id = codex_login::token_data::parse_chatgpt_jwt_claims(token)
        .map_err(|_| anyhow::anyhow!("invalid ChatGPT access token"))?
        .chatgpt_account_id;
    if let (Some(id), Some(claim)) = (&account_id, &claimed_id) {
        anyhow::ensure!(id == claim, "--chatgpt-account-id does not match the token");
    }
    // A token without an account claim cannot establish the supplied account's plan.
    let plan_override = claimed_id.is_none().then_some("unknown");
    let account_id = account_id
        .or(claimed_id)
        .context("token has no ChatGPT account ID; supply --chatgpt-account-id")?;
    anyhow::ensure!(
        !account_id.is_empty() && account_id.bytes().all(|b| b.is_ascii_graphic()),
        "invalid ChatGPT account ID"
    );
    CodexAuth::from_external_chatgpt_tokens(token, &account_id, plan_override)
        .map_err(|_| anyhow::anyhow!("invalid ChatGPT access token"))
}

pub(super) async fn load_exec_server_remote_auth_provider(
    config: &ExecutorConfig,
    base_url: &str,
    use_agent_identity_auth: bool,
) -> anyhow::Result<codex_api::SharedAuthProvider> {
    if use_agent_identity_auth {
        read_codex_access_token_from_env().ok_or_else(|| {
            anyhow::anyhow!("CODEX_ACCESS_TOKEN is required when --use-agent-identity-auth is set")
        })?;
        let auth = AuthManager::shared_from_auth_config(
            config.auth.clone(),
            /*enable_codex_api_key_env*/ false,
        )
        .await?
        .auth()
        .await
        .ok_or_else(|| anyhow::anyhow!("Agent Identity authentication is unavailable"))?;
        if !matches!(auth, CodexAuth::AgentIdentity(_)) {
            anyhow::bail!(
                "CODEX_ACCESS_TOKEN did not provide permitted Agent Identity authentication"
            );
        }
        return Ok(codex_model_provider::auth_provider_from_auth(&auth));
    }

    let (auth_manager, auth) = load_exec_server_remote_auth(
        config,
        "remote exec-server registration requires ChatGPT authentication or API key authentication; run `codex login` or set CODEX_API_KEY",
    )
    .await?;

    if !is_supported_exec_server_remote_auth(&auth) {
        anyhow::bail!(
            "remote exec-server registration requires ChatGPT authentication or API key authentication; Agent Identity auth requires --use-agent-identity-auth"
        );
    }

    if auth.is_api_key_auth() {
        validate_api_key_remote_host(base_url)?;
    }

    if auth.is_chatgpt_auth() {
        Ok(exec_server_auth::chatgpt_auth_provider(
            auth_manager,
            &auth,
        )?)
    } else {
        Ok(codex_model_provider::auth_provider_from_auth(&auth))
    }
}

pub(super) fn is_supported_exec_server_remote_auth(auth: &CodexAuth) -> bool {
    auth.is_chatgpt_auth() || auth.is_api_key_auth()
}

pub(super) fn validate_api_key_remote_host(base_url: &str) -> anyhow::Result<()> {
    let url = url::Url::parse(base_url)
        .map_err(|err| anyhow::anyhow!("invalid remote exec-server registration URL: {err}"))?;
    let host = url.host().ok_or_else(|| {
        anyhow::anyhow!("remote exec-server registration URL must include a host")
    })?;

    let is_loopback = match &host {
        url::Host::Domain(host) => host.eq_ignore_ascii_case("localhost"),
        url::Host::Ipv4(ip) => ip.is_loopback(),
        url::Host::Ipv6(ip) => ip.is_loopback(),
    };
    let is_openai_host = match &host {
        url::Host::Domain(host) => ["openai.com", "openai.org"].into_iter().any(|domain| {
            host.eq_ignore_ascii_case(domain)
                || host.to_ascii_lowercase().ends_with(&format!(".{domain}"))
        }),
        _ => false,
    };
    let is_allowed = match url.scheme() {
        "https" => is_loopback || is_openai_host,
        "http" => is_loopback,
        _ => false,
    };

    if !is_allowed {
        anyhow::bail!(
            "remote exec-server API-key authentication is restricted to HTTPS openai.com and openai.org hosts and subdomains or loopback hosts"
        );
    }

    Ok(())
}

pub(super) struct ExecutorConfig {
    pub auth: AuthConfig,
    pub http_client_factory: HttpClientFactory,
    #[cfg(target_os = "macos")]
    pub allowed_symlinked_codex_home: Option<AbsolutePathBuf>,
    pub managed_otel: Option<codex_config::OtelRequirementsToml>,
    pub otel: OtelConfig,
    pub diagnostic_log_capture: bool,
    pub analytics_enabled: Option<bool>,
    pub runtime_metrics: bool,
}

pub(super) async fn load_exec_server_config(
    root_config_overrides: &CliConfigOverrides,
    strict_config: bool,
    enable_cloud_config: bool,
    stdin_auth: Option<&CodexAuth>,
) -> anyhow::Result<ExecutorConfig> {
    let cli_overrides = root_config_overrides
        .parse_overrides()
        .map_err(anyhow::Error::msg)?;
    let codex_home = find_codex_home()?;
    let cwd = AbsolutePathBuf::current_dir()?;
    let fs = codex_exec_server::LOCAL_FS.as_ref();
    let effective = NetworkPolicyController::default();
    let mut options = ConfigLoadOptions {
        strict_config,
        ..Default::default()
    };

    if enable_cloud_config {
        let local = NetworkPolicyController::default();
        let application = codex_config::loader::load_local_application_requirements(
            fs,
            &LoaderOverrides::default(),
        )
        .await?
        .compose(Default::default())?;
        local.publish(
            local.policy().revision(),
            destination_policy(application.as_ref()),
        );
        let bootstrap = load_config_toml_with_layer_stack(
            fs,
            &codex_home,
            Some(&cwd),
            cli_overrides.clone(),
            options.clone(),
        )
        .await?;
        let bootstrap_auth = bind_bootstrap_auth(
            bootstrap_auth_config(&codex_home, &bootstrap)?,
            local.policy(),
            effective.policy(),
        );
        options.cloud_config_bundle = if let Some(auth) = stdin_auth {
            anyhow::ensure!(
                bootstrap_auth.allows_auth(auth),
                "ChatGPT authentication is not permitted for this account"
            );
            managed_config_bundle_loader_for_auth(bootstrap_auth, auth).await?
        } else {
            let auth_manager = AuthManager::shared_from_auth_config_with_auth_modes(
                bootstrap_auth.clone(),
                /*enable_codex_api_key_env*/ true,
                REMOTE_AUTH_MODES.to_vec(),
            )
            .await?;
            chatgpt_config_bundle_loader(
                auth_manager,
                bootstrap_auth
                    .chatgpt_base_url
                    .unwrap_or_else(|| codex_model_provider::DEFAULT_CHATGPT_BASE_URL.to_string()),
                bootstrap_auth.codex_home,
                bootstrap_auth
                    .auth_route_config
                    .http_client_factory()
                    .clone(),
            )
        };
    }

    let mut loaded =
        load_config_toml_with_layer_stack(fs, &codex_home, Some(&cwd), cli_overrides, options)
            .await?;
    codex_config::startup::reject_legacy_profile(&loaded.config_toml)?;
    loaded
        .config_toml
        .validate_model_provider_tables()
        .map_err(anyhow::Error::msg)?;
    let requirements = loaded.config_layer_stack.requirements();
    effective.publish(
        effective.policy().revision(),
        destination_policy(
            requirements
                .application
                .as_ref()
                .map(|requirement| &requirement.value),
        ),
    );

    let features = resolve_startup_features(
        &loaded.config_toml,
        requirements.feature_requirements.as_ref(),
    )?;
    let mut auth = auth_config_for_startup(&codex_home, &loaded, &features);
    if requirements.cli_auth_credentials_store.is_none() {
        auth.auth_credentials_store_mode =
            codex_config::startup::resolve_cli_auth_credentials_store_mode(
                auth.auth_credentials_store_mode,
                env!("CARGO_PKG_VERSION"),
            );
    }
    auth.chatgpt_base_url
        .get_or_insert_with(|| codex_model_provider::DEFAULT_CHATGPT_BASE_URL.to_string());
    let mut factory = http_client_factory(&features).with_network_policy(effective.policy());
    let model_provider = requirements
        .model_provider
        .as_ref()
        .map(|required| &required.value)
        .or(loaded.config_toml.model_provider.as_ref());
    if let Some(provider) = model_provider.and_then(|id| {
        requirements
            .model_providers
            .as_ref()
            .and_then(|providers| providers.value.get(id))
            .or_else(|| loaded.config_toml.configured_model_provider(id))
    }) && matches!(
        provider.gateway_oauth.as_ref(),
        Some(gateway) if gateway.uses_credential_export()
    ) {
        factory = factory.with_sensitive_header_protection();
    }
    if features.enabled(Feature::Psp) {
        factory =
            factory.with_chatgpt_cookies([http::HeaderValue::from_static("oai-chat-psp=true")]);
    }
    auth.auth_route_config = AuthRouteConfig::from_http_client_factory(factory.clone());
    let managed_otel = loaded
        .config_layer_stack
        .requirements_toml()
        .otel
        .as_deref()
        .cloned();
    let mut otel = loaded.config_toml.otel.take().unwrap_or_default();
    if let Some(managed) = &managed_otel {
        codex_config::apply_otel_requirements(&mut otel, managed);
    }
    Ok(ExecutorConfig {
        auth,
        http_client_factory: factory,
        #[cfg(target_os = "macos")]
        allowed_symlinked_codex_home: codex_config::allowed_symlinked_codex_home(
            &loaded.config_layer_stack,
            &codex_home,
        ),
        managed_otel,
        otel: codex_exec_server::startup_telemetry::resolve_config(otel, &mut Vec::new()),
        diagnostic_log_capture: loaded
            .config_toml
            .diagnostic_log_capture
            .unwrap_or_default(),
        analytics_enabled: loaded
            .config_toml
            .analytics
            .and_then(|config| config.enabled),
        runtime_metrics: features.enabled(Feature::RuntimeMetrics),
    })
}

async fn load_exec_server_remote_auth(
    config: &ExecutorConfig,
    missing_auth_error: &'static str,
) -> anyhow::Result<(Arc<AuthManager>, codex_login::CodexAuth)> {
    let auth_manager = AuthManager::shared_from_auth_config_with_auth_modes(
        config.auth.clone(),
        /*enable_codex_api_key_env*/ true,
        REMOTE_AUTH_MODES.to_vec(),
    )
    .await?;

    let auth = match auth_manager.auth().await {
        Some(auth) => auth,
        None => {
            auth_manager.reload().await;
            auth_manager
                .auth()
                .await
                .ok_or_else(|| anyhow::anyhow!(missing_auth_error))?
        }
    };

    Ok((auth_manager, auth))
}

#[cfg(test)]
#[path = "config_tests.rs"]
mod tests;
