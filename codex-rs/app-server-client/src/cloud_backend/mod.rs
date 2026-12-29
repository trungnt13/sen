//! The native Cloud conversation backend is not part of SEN.
use crate::AppServerClient;
use crate::legacy_core::config::Config;

pub const UNSUPPORTED: &str = "Cloud conversations are unsupported in SEN";

pub async fn connect(_config: &Config) -> color_eyre::Result<AppServerClient> {
    color_eyre::eyre::bail!(UNSUPPORTED);
}

/// Local rejection when recovery history no longer belongs to the bound sign-in.
#[derive(Debug, thiserror::Error)]
#[error("Your cloud sign-in changed or expired. Sign in again to access this conversation.")]
pub struct CloudRecoverySignInChanged;
