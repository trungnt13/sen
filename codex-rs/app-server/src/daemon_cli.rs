//! Desktop SSH entry points shared by the full CLI and the headless server.

use crate::AppServerTransport;
use clap::Args;
use clap::Parser;
use codex_app_server_daemon::BootstrapOptions;
use codex_app_server_daemon::LifecycleCommand;
use codex_app_server_daemon::RemoteControlMode;
use codex_core::config::find_codex_home;
use codex_utils_absolute_path::AbsolutePathBuf;
use codex_utils_cli::CliConfigOverrides;

#[derive(Debug, clap::Subcommand)]
pub enum DaemonAction {
    /// Install durable local app-server management for SSH-driven use.
    Bootstrap {
        /// Launch the managed app-server with remote control enabled.
        #[arg(long)]
        remote_control: bool,
    },
    /// Start the local app server daemon if it is not already running.
    Start,
    /// Restart the local app server daemon.
    Restart,
    /// Enable remote control for future starts and a currently running managed daemon.
    EnableRemoteControl,
    /// Disable remote control for future starts and a currently running managed daemon.
    DisableRemoteControl,
    /// Stop the local app server daemon.
    Stop,
    /// Print local CLI and running app-server versions as JSON.
    Version,
}

impl DaemonAction {
    pub async fn run(self, overrides: &CliConfigOverrides) -> anyhow::Result<String> {
        let command = match self {
            Self::Bootstrap { remote_control } => {
                let output = codex_app_server_daemon::bootstrap(BootstrapOptions {
                    remote_control_enabled: remote_control,
                })
                .await?;
                return Ok(serde_json::to_string(&output)?);
            }
            Self::EnableRemoteControl | Self::DisableRemoteControl => {
                let mode = if matches!(self, Self::EnableRemoteControl) {
                    RemoteControlMode::Enabled
                } else {
                    RemoteControlMode::Disabled
                };
                let output = codex_app_server_daemon::set_remote_control(mode).await?;
                return Ok(serde_json::to_string(&output)?);
            }
            Self::Stop => LifecycleCommand::Stop,
            Self::Version => LifecycleCommand::Version,
            Self::Start | Self::Restart => {
                let start = matches!(self, Self::Start);
                let action = if start { "start" } else { "restart" };
                let overrides = overrides.parse_overrides().map_err(anyhow::Error::msg)?;
                let layer = codex_config::build_cli_overrides_layer(&overrides);
                let features = layer
                    .get("features")
                    .and_then(toml::Value::as_table)
                    .into_iter()
                    .flatten()
                    .map(|(name, value)| (name.as_str(), value))
                    .collect::<std::collections::BTreeMap<_, _>>();
                let mut feature_overrides = std::collections::BTreeMap::new();
                // Match Features::apply_map's alias precedence.
                for (&name, &value) in &features {
                    if name == "imagegenext" && features.contains_key("image_generation") {
                        continue;
                    }
                    let value = if let Some(table) = value.as_table() {
                        let Some(enabled) = table.get(codex_features::feature_toggle_field(name))
                        else {
                            continue;
                        };
                        enabled
                    } else {
                        value
                    };
                    let feature = codex_features::feature_for_key(name).ok_or_else(|| {
                        anyhow::anyhow!("daemon {action} requires a boolean feature toggle: {name}")
                    })?;
                    let enabled = value.as_bool().ok_or_else(|| {
                        anyhow::anyhow!(
                            "daemon {action} requires a boolean enablement for features.{name}"
                        )
                    })?;
                    feature_overrides.insert(feature.key().to_string(), enabled);
                }
                if start {
                    LifecycleCommand::Start { feature_overrides }
                } else {
                    LifecycleCommand::Restart { feature_overrides }
                }
            }
        };
        let output = codex_app_server_daemon::run(command).await?;
        Ok(serde_json::to_string(&output)?)
    }
}

#[derive(Debug, Args)]
pub struct AppServerProxyCommand {
    /// Path to the app-server Unix domain socket to connect to.
    #[arg(long = "sock", value_name = "SOCKET_PATH", value_parser = parse_socket_path)]
    pub socket_path: Option<AbsolutePathBuf>,
}

fn parse_socket_path(raw: &str) -> Result<AbsolutePathBuf, String> {
    AbsolutePathBuf::relative_to_current_dir(raw)
        .map_err(|err| format!("failed to resolve socket path `{raw}`: {err}"))
}

impl AppServerProxyCommand {
    pub async fn run(self) -> anyhow::Result<()> {
        let socket_path = match self.socket_path {
            Some(socket_path) => socket_path,
            None => crate::app_server_control_socket_path(&find_codex_home()?)?,
        };
        codex_app_server_daemon::proxy_stdio(socket_path.as_path()).await
    }
}

#[derive(Debug, Default, Parser, Clone)]
pub struct FeatureToggles {
    /// Enable a feature (repeatable).
    #[arg(long = "enable", value_name = "FEATURE", action = clap::ArgAction::Append, global = true)]
    pub enable: Vec<String>,

    /// Disable a feature (repeatable).
    #[arg(long = "disable", value_name = "FEATURE", action = clap::ArgAction::Append, global = true)]
    pub disable: Vec<String>,
}

impl FeatureToggles {
    pub fn to_overrides(&self) -> anyhow::Result<Vec<String>> {
        let mut v = Vec::new();
        for feature in &self.enable {
            Self::validate_feature(feature)?;
            v.push(format!("features.{feature}=true"));
        }
        for feature in &self.disable {
            Self::validate_feature(feature)?;
            v.push(format!("features.{feature}=false"));
        }
        Ok(v)
    }

    pub fn validate_feature(feature: &str) -> anyhow::Result<()> {
        if codex_features::is_known_feature_key(feature) {
            Ok(())
        } else {
            anyhow::bail!("Unknown feature flag: {feature}")
        }
    }
}

// Older launchers replay saved feature toggles on the default control socket.
// They may omit both --managed-daemon and --analytics-default-enabled.
pub fn validate_server_overrides(
    listen: Option<&AppServerTransport>,
    overrides: &CliConfigOverrides,
) -> Result<(), String> {
    if !overrides.raw_overrides.is_empty()
        && let Some(transport @ AppServerTransport::UnixSocket { .. }) = listen
        && AppServerTransport::from_listen_url("unix://").is_ok_and(|daemon| *transport == daemon)
        && overrides.raw_overrides.iter().all(|entry| {
            let Some((key, "true" | "false")) = entry
                .strip_prefix("features.")
                .and_then(|s| s.split_once('='))
            else {
                return false;
            };
            key.split('.').all(|part| {
                !part.is_empty()
                    && part
                        .bytes()
                        .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-'))
            })
        })
    {
        return Ok(());
    }
    overrides.legacy_keys().map(|_| ())
}
