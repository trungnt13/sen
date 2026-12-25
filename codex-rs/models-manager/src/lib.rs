pub mod cache;
mod catalog;
pub mod collaboration_mode_presets;
pub(crate) mod config;
mod etag;
mod external_models;
mod lookup;
pub mod manager;
pub mod model_info;
pub mod model_presets;
mod originator;
pub use external_models::ExternalModels;
pub use external_models::bundled_model;
pub use external_models::models as bundled_models;
pub use external_models::provider_for_model;
pub use external_models::provider_has_model_bindings;
pub mod test_support;

pub use catalog::CatalogModel;
pub use catalog::ModelOrigin;
pub use codex_protocol::auth::AuthMode;
pub use config::ModelsManagerConfig;
pub use etag::EtagHint;
pub use lookup::CatalogLookupPurpose;
pub use originator::ModelCatalogOriginator;

/// Load the bundled model catalog shipped with `codex-models-manager`.
pub fn bundled_models_response()
-> std::result::Result<codex_protocol::openai_models::ModelsResponse, serde_json::Error> {
    const LEN: usize = include_bytes!("../models.json").len();
    let models = include_bytes!(concat!(env!("OUT_DIR"), "/models.json.zst"));
    let models = zstd::bulk::decompress(models, LEN).map_err(serde::de::Error::custom)?;
    serde_json::from_slice(&models)
}

/// Convert the client version string to a whole version string (e.g. "1.2.3-alpha.4" -> "1.2.3").
pub fn client_version_to_whole() -> String {
    format!(
        "{}.{}.{}",
        env!("CARGO_PKG_VERSION_MAJOR"),
        env!("CARGO_PKG_VERSION_MINOR"),
        env!("CARGO_PKG_VERSION_PATCH")
    )
}
