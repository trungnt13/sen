//! Command-line startup shared by `codex exec-server` and `codex-exec-server`.
//!
//! Transport, configuration, authentication, and shutdown are kept together.

use std::sync::Arc;

use clap::Parser;
use codex_arg0::Arg0DispatchPaths;
use codex_exec_server::ExecServerRuntimeOptions;
use codex_exec_server::RequestDispatchMode;
use codex_http_client::HttpClientFactory;
use codex_http_client::NetworkPolicyController;
use codex_http_client::OutboundProxyPolicy;
use codex_utils_cli::CliConfigOverrides;
use codex_websocket_auth::WebsocketAuthArgs;

use crate::config::load_exec_server_config;
use crate::config::load_exec_server_remote_auth_provider;
use crate::config::read_chatgpt_stdin_auth;
use crate::exec_server_credential::ExecutorCredentialPipe;
use crate::exec_server_telemetry;
use crate::exec_server_telemetry::ParentLifetime;

/// [EXPERIMENTAL] Run the standalone exec-server service.
#[derive(Debug, Parser)]
pub struct ExecServerCommand {
    #[command(subcommand)]
    pub(super) command: Option<ExecServerSubcommand>,

    /// Error out when config.toml contains fields that are not recognized by this version of Codex.
    #[arg(
        id = "exec_server_strict_config",
        long = "strict-config",
        default_value_t = false,
        global = true
    )]
    pub strict_config: bool,

    /// Linux PID namespace: isolate (default) or inherit. Inherit allows signals to
    /// other same-UID processes; enable only when provisioning a dedicated environment.
    #[arg(long, value_name = "MODE", default_value = "isolate", global = true)]
    linux_sandbox_pid_namespace: codex_sandboxing::LinuxSandboxPidNamespace,

    /// Route managed Linux sandbox TCP through the SOCKS proxy.
    #[arg(long, global = true)]
    linux_sandbox_transparent_tcp: bool,

    /// Require this HTTP CONNECT proxy for raw TCP from the managed SOCKS listener.
    #[arg(long, value_name = "HOST:PORT", global = true)]
    tcp_upstream_proxy: Option<codex_exec_server::TcpUpstreamProxy>,

    /// Allow permitted private IP destinations to use the configured upstream proxy.
    /// If no valid upstream proxy applies to the request protocol, connect directly.
    /// Loopback stays local. This flag does not require upstream routing.
    #[arg(
        long,
        env = "CODEX_EXEC_SERVER_PROXY_PRIVATE_IPS_VIA_UPSTREAM",
        global = true
    )]
    proxy_private_ips_via_upstream: bool,

    /// Concurrent requests per connection. Use 1 for sequential processing.
    #[arg(
        long = "concurrent-requests",
        value_name = "COUNT",
        default_value = RequestDispatchMode::DEFAULT_CONCURRENT_REQUESTS
    )]
    request_dispatch_mode: RequestDispatchMode,

    /// Transport endpoint URL. Supported values: `ws://IP:PORT` (default), `stdio`, `stdio://`, `stdio-mux`.
    #[arg(long = "listen", value_name = "URL")]
    listen: Option<String>,

    #[command(flatten)]
    websocket_auth: WebsocketAuthArgs,

    /// Register this exec-server as a remote environment using the given base URL.
    #[arg(
        long = "remote",
        id = "exec_server_remote",
        value_name = "URL",
        requires = "environment_id",
        global = true
    )]
    remote: Option<String>,

    /// Transport used for the remote executor connection.
    #[arg(
        long = "remote-transport",
        id = "remote_transport",
        value_name = "REMOTE_TRANSPORT",
        value_parser = ["noise"],
        default_value = "noise",
        requires = "exec_server_remote",
        global = true
    )]
    _remote_transport: String,

    /// Environment id to attach to when registering remotely.
    #[arg(long = "environment-id", value_name = "ID", global = true)]
    environment_id: Option<String>,

    /// Human-readable environment name.
    #[arg(long = "name", value_name = "NAME", global = true)]
    name: Option<String>,

    /// Use Agent Identity auth from CODEX_ACCESS_TOKEN for remote registration.
    #[arg(
        long = "use-agent-identity-auth",
        requires = "exec_server_remote",
        global = true
    )]
    use_agent_identity_auth: bool,

    /// Read one registration bearer from stdin.
    #[arg(
        long,
        requires = "exec_server_remote",
        conflicts_with_all = ["use_agent_identity_auth", "executor_credential_stdin"],
        global = true
    )]
    registration_bearer_stdin: bool,

    /// Read rotating executor credentials from stdin; exit when the pipe closes.
    #[arg(
        long = "executor-credential-stdin",
        requires = "exec_server_remote",
        conflicts_with = "use_agent_identity_auth",
        global = true
    )]
    executor_credential_stdin: bool,

    /// Read a ChatGPT access token from stdin for HTTPS registration.
    #[arg(
        long,
        requires = "exec_server_remote",
        conflicts_with_all = ["use_agent_identity_auth", "executor_credential_stdin", "registration_bearer_stdin"]
    )]
    chatgpt_token_stdin: bool,

    /// ChatGPT account ID. Must match the token's account claim when present.
    #[arg(long, value_name = "ID", requires = "chatgpt_token_stdin")]
    chatgpt_account_id: Option<String>,

    /// Exit when the parent-owned standard-input pipe closes.
    #[arg(
        long = "exit-on-stdin-close",
        env = codex_exec_server::CODEX_EXEC_SERVER_EXIT_ON_STDIN_CLOSE_ENV_VAR,
        requires_if("true", "exec_server_remote"),
        global = true
    )]
    exit_on_stdin_close: bool,
}

impl ExecServerCommand {
    /// Starts the executor with the given runtime paths and configuration overrides.
    pub async fn run(
        mut self,
        arg0_paths: &Arg0DispatchPaths,
        root_config_overrides: &CliConfigOverrides,
    ) -> anyhow::Result<()> {
        let strict_config = self.strict_config;
        self.validate_remote_options()?;
        let enable_cloud_config = self.should_load_cloud_config();
        let forward = match self.command {
            Some(ExecServerSubcommand::Update) => {
                anyhow::ensure!(
                    self.remote.is_none() && self.listen.is_none(),
                    "update is local and cannot be combined with --remote or --listen"
                );
                return codex_arg0::update_current_package();
            }
            Some(ExecServerSubcommand::Forward { connect }) => Some(connect),
            None => None,
        };
        let websocket_auth = self.websocket_auth.try_into_settings()?;
        if websocket_auth.config.is_some() && (self.remote.is_some() || forward.is_some()) {
            anyhow::bail!("WebSocket listener auth cannot be used with --remote or forward");
        }
        let codex_self_exe = arg0_paths
            .codex_self_exe
            .clone()
            .ok_or_else(|| anyhow::anyhow!("Codex executable path is not configured"))?;
        let mut runtime_paths = ExecServerRuntimeOptions::new(
            codex_self_exe,
            arg0_paths.codex_linux_sandbox_exe.clone(),
        )?
        .with_linux_sandbox_pid_namespace(self.linux_sandbox_pid_namespace)
        .with_linux_sandbox_transparent_tcp(self.linux_sandbox_transparent_tcp)
        .with_proxy_private_ips_via_upstream(self.proxy_private_ips_via_upstream);
        runtime_paths.tcp_upstream_proxy = self.tcp_upstream_proxy.take();
        // Config loading below owns error handling (non-strict stdio can proceed
        // without config). Never retain other startup flags in the executor.
        if let Ok(overrides) = root_config_overrides.parse_overrides() {
            let cli_flags = codex_config::build_cli_overrides_layer(&overrides);
            runtime_paths.prefer_mxc = cli_flags
                .get("features")
                .and_then(|features| features.get("prefer_mxc"))
                .and_then(toml::Value::as_bool);
        }
        if let Some(base_url) = self.remote.take() {
            let environment_id = self.environment_id.take().ok_or_else(|| {
                anyhow::anyhow!("--environment-id is required when --remote is set")
            })?;
            let registration_auth = self
                .registration_bearer_stdin
                .then(codex_exec_server::registration_auth_from_stdin)
                .transpose()?;
            let stdin_auth = if self.chatgpt_token_stdin {
                codex_http_client::validate_https_endpoint_url(&base_url, "ChatGPT token registry")
                    .map_err(anyhow::Error::msg)?;
                Some(read_chatgpt_stdin_auth(self.chatgpt_account_id.take())?)
            } else {
                None
            };
            let config = load_exec_server_config(
                root_config_overrides,
                strict_config,
                enable_cloud_config,
                stdin_auth.as_ref(),
            );
            let mut parent_lifetime = if self.exit_on_stdin_close && stdin_auth.is_some() {
                ParentLifetime::MonitoredStdin(exec_server_telemetry::monitor_stdin_close())
            } else if self.exit_on_stdin_close {
                ParentLifetime::StdinPipe
            } else {
                ParentLifetime::Independent
            };
            let config = match &mut parent_lifetime {
                ParentLifetime::MonitoredStdin(closed) => tokio::select! {
                    biased;
                    _ = closed => return Ok(()),
                    config = config => config?,
                },
                ParentLifetime::StdinPipe | ParentLifetime::Independent => config.await?,
            };
            // Configured exporters may contain account-wide credentials or client keys.
            // The scoped executor must not initialize those exporters.
            let telemetry_config = (!self.executor_credential_stdin).then_some(&config);
            let (_otel, telemetry) = exec_server_telemetry::init(telemetry_config);
            let mut credential_provider = None;
            let auth_provider: codex_api::SharedAuthProvider = if self.executor_credential_stdin {
                let ExecutorCredentialPipe {
                    provider,
                    parent_closed,
                } = ExecutorCredentialPipe::from_stdin(environment_id.trim().to_string());
                provider.wait_for_initial().await?;
                parent_lifetime = ParentLifetime::MonitoredStdin(parent_closed);
                credential_provider = Some(Arc::clone(&provider));
                provider
            } else if let Some(auth) = stdin_auth {
                anyhow::ensure!(
                    config.auth.allows_auth(&auth),
                    "ChatGPT authentication is not permitted for this account"
                );
                codex_model_provider::auth_provider_from_auth(&auth)
            } else if let Some(provider) = registration_auth {
                provider
            } else {
                load_exec_server_remote_auth_provider(
                    &config,
                    &base_url,
                    self.use_agent_identity_auth,
                )
                .await?
            };
            let mut remote_config = codex_exec_server::RemoteEnvironmentConfig::new_with_transport(
                base_url,
                environment_id,
                if let Some(listen) = self.listen.as_deref() {
                    let address = listen
                        .strip_prefix("ws://")
                        .and_then(|s| s.parse().ok())
                        .ok_or_else(|| anyhow::anyhow!("remote --listen requires ws://IP:PORT"))?;
                    codex_exec_server::RemoteEnvironmentTransport::NoiseInbound(address)
                } else {
                    codex_exec_server::RemoteEnvironmentTransport::Noise
                },
                auth_provider,
                config.http_client_factory.clone(),
            )?;
            if self.executor_credential_stdin || self.registration_bearer_stdin {
                remote_config = remote_config.with_executor_credential_auth()?;
            } else if self.chatgpt_token_stdin {
                remote_config = remote_config.with_registry_bearer_redaction();
            }
            if let Some(name) = self.name {
                remote_config.name = name;
            }
            remote_config.request_dispatch_mode = self.request_dispatch_mode;
            let remote_config = remote_config.with_telemetry(telemetry);
            let (shutdown_sender, shutdown_receiver) = tokio::sync::oneshot::channel();
            #[cfg(target_os = "macos")]
            let runtime_paths = runtime_paths
                .with_allowed_symlinked_codex_home(config.allowed_symlinked_codex_home);
            let result = exec_server_telemetry::run_until_shutdown(
                async move {
                    let shutdown = async move {
                        let _ = shutdown_receiver.await;
                    };
                    match forward {
                        Some(connect) => {
                            codex_exec_server::run_remote_environment_forward_until_shutdown(
                                remote_config,
                                connect,
                                shutdown,
                            )
                            .await
                        }
                        None => {
                            codex_exec_server::run_remote_environment_until_shutdown(
                                remote_config,
                                runtime_paths,
                                shutdown,
                            )
                            .await
                        }
                    }
                    .map_err(anyhow::Error::new)
                },
                parent_lifetime,
                exec_server_telemetry::ShutdownBehavior::Graceful(shutdown_sender),
            )
            .await;
            if let Some(provider) = credential_provider {
                provider.check_pipe_failure()?;
            }
            result
        } else {
            let config_result = load_exec_server_config(
                root_config_overrides,
                strict_config,
                enable_cloud_config,
                /*stdin_auth*/ None,
            )
            .await;
            let config = if strict_config {
                Some(config_result?)
            } else {
                config_result.ok()
            };
            let (_otel, telemetry) = exec_server_telemetry::init(config.as_ref());
            #[cfg(target_os = "macos")]
            let runtime_paths = runtime_paths.with_allowed_symlinked_codex_home(
                config
                    .as_ref()
                    .and_then(|config| config.allowed_symlinked_codex_home.clone()),
            );
            let http_client_factory = config
                .as_ref()
                .map(|config| config.http_client_factory.clone())
                .unwrap_or_else(|| {
                    // Local processes can still run, but their HTTP policy could not be loaded.
                    let policy = NetworkPolicyController::default();
                    policy.unavailable(policy.policy().revision());
                    HttpClientFactory::new(OutboundProxyPolicy::ReqwestDefault)
                        .with_network_policy(policy.policy())
                });
            let listen_url = self
                .listen
                .unwrap_or_else(|| codex_exec_server::DEFAULT_LISTEN_URL.to_string());
            let run = exec_server_telemetry::run_until_shutdown(
                codex_exec_server::run_main_with_telemetry(
                    &listen_url,
                    runtime_paths,
                    telemetry,
                    http_client_factory,
                    self.request_dispatch_mode,
                    websocket_auth,
                ),
                ParentLifetime::Independent,
                exec_server_telemetry::ShutdownBehavior::Immediate,
            );
            run.await.map_err(anyhow::Error::from_boxed)
        }
    }

    fn should_load_cloud_config(&self) -> bool {
        self.remote.is_some()
            && self.command.is_none()
            && !self.executor_credential_stdin
            && !self.registration_bearer_stdin
            && !self.use_agent_identity_auth
    }

    fn validate_remote_options(&self) -> anyhow::Result<()> {
        // Clap checks global flag conflicts separately on either side of `forward`.
        if self.registration_bearer_stdin && self.executor_credential_stdin {
            anyhow::bail!(
                "--registration-bearer-stdin cannot be used with --executor-credential-stdin"
            );
        }
        anyhow::ensure!(
            !self.chatgpt_token_stdin || self.command.is_none(),
            "--chatgpt-token-stdin cannot be used with forward"
        );
        anyhow::ensure!(
            self.remote.is_none()
                || self.listen.is_none()
                || (self.command.is_none()
                    && self.listen.as_deref().is_some_and(|s| s
                        .strip_prefix("ws://")
                        .is_some_and(|v| v.parse::<std::net::SocketAddr>().is_ok()))),
            "remote --listen requires ws://IP:PORT and no forward"
        );
        Ok(())
    }
}

#[derive(Debug, clap::Subcommand)]
pub(super) enum ExecServerSubcommand {
    /// Update this SEN package to the latest release.
    Update,
    /// Register an existing WebSocket exec-server as a remote environment.
    Forward {
        /// Destination exec-server WebSocket URL.
        #[arg(long, value_name = "URL", requires = "exec_server_remote")]
        connect: String,
    },
}

#[cfg(test)]
#[path = "exec_server_args_tests.rs"]
mod tests;
