#![recursion_limit = "256"]

use clap::CommandFactory;
use clap::Parser;
use codex_app_server::AppServerCodeModeHostArgs;
use codex_app_server::AppServerProxyCommand;
use codex_app_server::AppServerRuntimeOptions;
use codex_app_server::AppServerTransport;
use codex_app_server::DaemonAction;
use codex_app_server::FeatureToggles;
use codex_app_server::PluginMcpLaunchArgs;
use codex_app_server::PluginStartupTasks;
use codex_app_server::StartupConfigArgs;
use codex_app_server::run_main_with_transport_options;
use codex_arg0::Arg0DispatchPaths;
use codex_arg0::arg0_dispatch_or_else;
use codex_config::LoaderOverrides;
use codex_protocol::protocol::SessionSource;
use codex_utils_cli::CliConfigOverrides;
use codex_websocket_auth::WebsocketAuthArgs;
use std::path::PathBuf;

#[cfg(all(
    target_os = "linux",
    target_env = "musl",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
#[global_allocator]
static ALLOCATOR: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

#[cfg(all(
    target_os = "linux",
    target_env = "musl",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
// Override jemalloc's weak const char * symbol with a thin pointer, not a byte array.
// `start_memory_purge_thread` later adds the thread that returns freed pages.
#[unsafe(export_name = "_rjem_malloc_conf")]
static MALLOC_CONF: &u8 =
    &b"narenas:2,dirty_decay_ms:250,muzzy_decay_ms:0,tcache_max:4096,max_background_threads:1\0"[0];

// Debug-only test hook: lets integration tests point the server at a temporary
// managed config file without writing to /etc.
const MANAGED_CONFIG_PATH_ENV_VAR: &str = "CODEX_APP_SERVER_MANAGED_CONFIG_PATH";
const DISABLE_MANAGED_CONFIG_ENV_VAR: &str = "CODEX_APP_SERVER_DISABLE_MANAGED_CONFIG";

#[derive(Debug, clap::Subcommand)]
enum ServerCommand {
    /// Update this SEN package to the latest release.
    Update,
    /// Manage the local app-server daemon.
    #[command(subcommand)]
    Daemon(DaemonAction),
    /// Proxy stdio bytes to the running app-server control socket.
    Proxy(AppServerProxyCommand),
}

#[derive(Debug, Parser)]
#[command(version)]
struct AppServerArgs {
    #[command(subcommand)]
    command: Option<ServerCommand>,
    #[command(flatten)]
    feature_toggles: FeatureToggles,
    #[command(flatten)]
    startup_config: StartupConfigArgs,
    #[arg(long, conflicts_with = "listen")]
    stdio: bool,
    #[arg(long)]
    analytics_default_enabled: bool,

    #[command(flatten)]
    server_startup: codex_utils_cli::ServerStartupOptions,

    /// Load frozen cloud skills from a JSON snapshot instead of a live skill service.
    #[arg(long, value_name = "PATH")]
    cloud_skills_snapshot: Option<PathBuf>,
    #[command(flatten)]
    config_overrides: CliConfigOverrides,

    #[command(flatten)]
    code_mode_host: AppServerCodeModeHostArgs,

    /// Transport endpoint URL. Supported values: `stdio://` (default),
    /// `unix://`, `unix://PATH`, `ws://IP:PORT`, `off`.
    #[arg(
        long = "listen",
        value_name = "URL",
        default_value = AppServerTransport::DEFAULT_LISTEN_URL
    )]
    listen: AppServerTransport,

    /// Session source used to derive product restrictions and metadata.
    #[arg(
        long = "session-source",
        value_name = "SOURCE",
        default_value = "vscode",
        value_parser = SessionSource::from_startup_arg
    )]
    session_source: SessionSource,

    #[command(flatten)]
    auth: WebsocketAuthArgs,

    /// Fail if config.toml contains unknown configuration fields.
    #[arg(long = "strict-config", default_value_t = false)]
    strict_config: bool,

    /// Hidden debug-only test hook used by integration tests that spawn the
    /// production app-server binary.
    #[cfg(debug_assertions)]
    #[arg(long = "disable-plugin-startup-tasks-for-tests", hide = true)]
    disable_plugin_startup_tasks_for_tests: bool,

    /// Enable remote control for this app-server process without changing persistence.
    #[arg(long = "remote-control", hide = true)]
    remote_control: bool,

    /// Save loaded threads during managed daemon shutdown.
    #[arg(long, hide = true)]
    managed_daemon: bool,

    #[command(flatten)]
    plugin_mcp_launch: PluginMcpLaunchArgs,
}

// Desktop and managed launches use the full CLI prefix. Keep direct stdio launches unchanged.
fn server_args() -> impl Iterator<Item = std::ffi::OsString> {
    std::env::args_os()
        .enumerate()
        .filter_map(|(index, arg)| (index != 1 || arg != "app-server").then_some(arg))
}

fn main() -> anyhow::Result<()> {
    // SAFETY: no runtime or helper threads have started.
    unsafe { codex_arg0::discard_pane_credentials() };

    if std::env::args_os().nth(/*n*/ 1).as_deref()
        == Some(std::ffi::OsStr::new("--asm-native-tools"))
    {
        return codex_core::run_native_tool_cli();
    }
    #[cfg(target_os = "linux")]
    if AppServerArgs::try_parse_from(server_args()).is_ok() {
        codex_arg0::reexec_with_process_name("sen");
    }
    let remote_control_disabled = codex_app_server::take_remote_control_disabled_env();
    arg0_dispatch_or_else(move |arg0_paths: Arg0DispatchPaths| async move {
        #[cfg(target_os = "linux")]
        if let Err(error) = std::fs::write("/proc/self/comm", "sen-app-server") {
            eprintln!("WARNING: could not set Linux process label: {error}");
        }
        codex_arg0::start_memory_purge_thread();
        let AppServerArgs {
            command,
            startup_config,
            feature_toggles,
            stdio,
            analytics_default_enabled,
            server_startup,
            cloud_skills_snapshot,
            mut config_overrides,
            code_mode_host,
            listen,
            session_source,
            auth,
            strict_config,
            #[cfg(debug_assertions)]
            disable_plugin_startup_tasks_for_tests,
            remote_control,
            managed_daemon,
            plugin_mcp_launch,
        } = AppServerArgs::parse_from(server_args());
        if command.is_some() {
            anyhow::ensure!(
                !strict_config
                    && server_startup == codex_utils_cli::ServerStartupOptions::default()
                    && !startup_config.print_startup_config
                    && !startup_config.startup_oauth,
                "server startup options require a direct app-server launch"
            );
            if !config_overrides.raw_overrides.is_empty() {
                config_overrides = codex_utils_cli::collect_config_overrides(
                    AppServerArgs::command(),
                    server_args(),
                )?;
            }
        }
        let log_dir_requested = server_startup.log_dir_requested();
        let validation = codex_app_server::validate_server_overrides(
            command.is_none().then_some(&listen),
            &config_overrides,
        );
        config_overrides
            .raw_overrides
            .extend(feature_toggles.to_overrides()?);
        let legacy_option_warnings = server_startup.apply(&mut config_overrides);
        let loader_overrides = if disable_managed_config_from_debug_env() {
            LoaderOverrides::without_managed_config_for_tests()
        } else {
            managed_config_path_from_debug_env()
                .map(LoaderOverrides::with_managed_config_path_for_tests)
                .unwrap_or_default()
        };
        if startup_config.print_startup_config || startup_config.startup_oauth {
            codex_app_server::print_startup_config(
                arg0_paths,
                validation.map(|()| config_overrides),
                loader_overrides,
                strict_config,
                startup_config,
            )
            .await?;
            return Ok(());
        }
        validation.map_err(anyhow::Error::msg)?;
        match command {
            Some(ServerCommand::Update) => return codex_arg0::update_current_package(),
            Some(ServerCommand::Daemon(action)) => {
                println!("{}", action.run(&config_overrides).await?);
                return Ok(());
            }
            Some(ServerCommand::Proxy(proxy)) => return proxy.run().await,
            None => {}
        }
        let transport = if stdio {
            AppServerTransport::Stdio
        } else {
            listen
        };
        if managed_daemon && matches!(transport, AppServerTransport::UnixSocket { .. }) {
            let _ = codex_app_server_daemon::maintain_stderr_log();
        }
        let auth = auth.try_into_settings()?;
        let mut runtime_options = AppServerRuntimeOptions {
            log_dir_requested,
            legacy_option_warnings,
            cloud_skills_snapshot,
            code_mode_host_transport: code_mode_host.into(),
            managed_daemon,
            plugin_mcp_launch,
            ..Default::default()
        };
        #[cfg(debug_assertions)]
        if disable_plugin_startup_tasks_for_tests {
            runtime_options.plugin_startup_tasks = PluginStartupTasks::Skip;
        }
        runtime_options.remote_control_startup_mode =
            match (remote_control, remote_control_disabled) {
                (true, _) => codex_app_server::RemoteControlStartupMode::EnabledEphemeral,
                (false, true) => codex_app_server::RemoteControlStartupMode::DisabledEphemeral,
                (false, false) => codex_app_server::RemoteControlStartupMode::ResolvePersisted,
            };

        let exit = run_main_with_transport_options(
            arg0_paths,
            config_overrides,
            loader_overrides,
            strict_config,
            analytics_default_enabled,
            transport,
            session_source,
            auth,
            runtime_options,
        )
        .await?;
        if exit == codex_app_server::AppServerExit::Forced {
            // Runtime teardown can wait forever for blocked rollout I/O.
            std::process::exit(0);
        }
        Ok(())
    })
}

fn disable_managed_config_from_debug_env() -> bool {
    #[cfg(debug_assertions)]
    {
        if let Ok(value) = std::env::var(DISABLE_MANAGED_CONFIG_ENV_VAR) {
            return matches!(value.as_str(), "1" | "true" | "TRUE" | "yes" | "YES");
        }
    }

    false
}

fn managed_config_path_from_debug_env() -> Option<PathBuf> {
    #[cfg(debug_assertions)]
    {
        if let Ok(value) = std::env::var(MANAGED_CONFIG_PATH_ENV_VAR) {
            return if value.is_empty() {
                None
            } else {
                Some(PathBuf::from(value))
            };
        }
    }

    None
}

#[cfg(test)]
#[path = "main_tests.rs"]
mod tests;
