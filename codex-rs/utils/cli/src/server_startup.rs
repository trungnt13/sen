//! Options resolved once for a directly launched app server. Clients that
//! share a server configure these settings in its config file.

use crate::CliConfigOverrides;
use toml::Value;

#[derive(clap::Args, Debug, Default, PartialEq)]
pub struct ServerStartupOptions {
    /// Select where this server stores primary Codex account credentials.
    ///
    /// Managed storage requirements take precedence, including for ephemeral storage.
    /// In local development builds, auto uses file storage.
    #[arg(long, value_name = "STORE", value_parser = credential_stores())]
    auth_credentials_store: Option<String>,

    /// Select a built-in or locally configured model provider at server startup.
    #[arg(long, value_name = "ID", value_parser = clap::builder::NonEmptyStringValueParser::new())]
    model_provider: Option<String>,

    /// Load the model catalog from a JSON file.
    ///
    /// Relative paths resolve from the server's launch directory.
    /// Keep the file available while the server is running.
    #[arg(long, value_name = "PATH", value_hint = clap::ValueHint::FilePath, value_parser = startup_path)]
    model_catalog_file: Option<String>,

    /// Select a login method, subject to managed login restrictions.
    ///
    /// This server ignores saved credentials that use a different method.
    #[arg(long, value_name = "METHOD", value_parser = ["chatgpt", "api"])]
    forced_login_method: Option<String>,

    /// Directory for this server's SQLite logs when diagnostic capture is enabled.
    #[arg(long, value_name = "DIR", value_hint = clap::ValueHint::DirPath, value_parser = startup_path)]
    log_dir: Option<String>,
}

fn is_local_dev_build() -> bool {
    env!("CARGO_PKG_VERSION") == "0.0.0"
}

// Core redirects keyring storage to a file in development builds. Only offer
// an explicit keyring selection when the server can honor it.
fn credential_stores() -> clap::builder::PossibleValuesParser {
    if is_local_dev_build() {
        clap::builder::PossibleValuesParser::new(["file", "auto", "ephemeral"])
    } else {
        clap::builder::PossibleValuesParser::new(["file", "keyring", "auto", "ephemeral"])
    }
}

// Resolve once, before the server handles requests with different working directories.
fn startup_path(value: &str) -> Result<String, String> {
    // Let the config loader expand paths relative to the user's home.
    if std::path::Path::new(value).starts_with("~") {
        return Ok(value.to_string());
    }
    std::path::absolute(value)
        .map_err(|err| err.to_string())?
        .into_os_string()
        .into_string()
        .map_err(|_| "expected a UTF-8 path".to_string())
}

impl ServerStartupOptions {
    pub fn log_dir_requested(&self) -> bool {
        self.log_dir.is_some()
    }

    fn options(self) -> impl IntoIterator<Item = (&'static str, &'static str, Option<Value>)> {
        [
            (
                "log_dir",
                "--log-dir <DIR>",
                self.log_dir.map(Value::String),
            ),
            (
                "forced_login_method",
                "--forced-login-method <METHOD>",
                self.forced_login_method.map(Value::String),
            ),
            (
                "model_catalog_json",
                "--model-catalog-file <PATH> to select a catalog from the launch directory. \
                 For a trusted project's threads, set model_catalog_json in its .codex/config.toml \
                 instead (paths are relative to .codex). By default, model/list uses the launch catalog",
                self.model_catalog_file.map(Value::String),
            ),
            (
                "model_provider",
                "--model-provider <ID>",
                self.model_provider.map(Value::String),
            ),
            (
                "cli_auth_credentials_store",
                if is_local_dev_build() {
                    "--auth-credentials-store <STORE>. In this development build, \
                     --auth-credentials-store file preserves the file fallback for keyring"
                } else {
                    "--auth-credentials-store <STORE>"
                },
                self.auth_credentials_store.map(Value::String),
            ),
        ]
    }

    /// Apply options after explicit config overrides and return migration messages
    /// for the server to log once its tracing subscriber is ready.
    pub fn apply(self, overrides: &mut CliConfigOverrides) -> Vec<String> {
        let mut warnings = Vec::new();
        for (key, flag, value) in self.options() {
            if overrides.raw_overrides.iter().any(|raw| {
                raw.split_once('=')
                    .is_some_and(|(name, _)| name.trim() == key)
            }) {
                warnings.push(format!("-c/--config for {key} is deprecated. Use {flag}."));
            }
            if let Some(value) = value {
                overrides.raw_overrides.push(format!("{key}={value}"));
            }
        }
        warnings
    }
}
