//! Keeps Statsig disabled for SEN launch paths.

use std::sync::Arc;

use codex_login::AuthManager;
use serde_json::Map;
use serde_json::Value;

use crate::config::Config;

#[derive(Clone, Copy)]
pub struct Gate;

impl Gate {
    pub const fn new(_name: &'static str) -> Self {
        Self
    }

    pub fn is_enabled(self) -> bool {
        false
    }
}

#[derive(Clone, Copy)]
pub struct DynamicConfig;

impl DynamicConfig {
    pub const fn new(_name: &'static str) -> Self {
        Self
    }

    pub fn value(self) -> Map<String, Value> {
        Map::new()
    }
}

pub struct StatsigRuntime;

impl StatsigRuntime {
    pub fn current() -> Option<Arc<Self>> {
        None
    }

    pub async fn finish(_runtime: Option<Arc<Self>>) {}
}

/// Identifies the launch surface that requested the flag store.
pub enum StatsigSurface {
    Cli,
    Exec,
    AppServer,
    Tui,
    Sandbox,
    ExecServer,
    RemoteExecutor,
}

/// The credential source selected by the launch path.
pub enum HostIdentity {
    ServingAccount { auth: Arc<AuthManager> },
    LocalAccount,
    Installation,
}

impl Config {
    pub fn statsig_enabled(&self) -> bool {
        false
    }

    pub async fn start_statsig(
        &self,
        _surface: StatsigSurface,
        _identity: HostIdentity,
    ) -> Option<Arc<StatsigRuntime>> {
        None
    }
}
