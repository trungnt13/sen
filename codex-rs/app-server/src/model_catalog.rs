//! Loads the model catalog for the current effective provider configuration.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use codex_core::ThreadManager;
use codex_core::config::Config;
use codex_features::Feature;
use codex_model_provider_info::OPENAI_PROVIDER_ID;
use codex_model_provider_info::WireApi;
use codex_models_manager::CatalogModel;
use codex_models_manager::ModelOrigin;
use codex_models_manager::manager::RefreshStrategy;
use codex_models_manager::manager::SharedModelsManager;
use codex_protocol::openai_models::InputModality;
use codex_protocol::openai_models::ModelPreset;
use codex_protocol::openai_models::ModelVisibility;
use codex_protocol::openai_models::NativeRuntime;
use tokio::sync::Mutex;

use crate::config_manager::ConfigManager;
use crate::config_manager::StartupConfig;

/// Refreshes catalog routing without changing the routes retained by existing threads.
pub(crate) struct ModelCatalog {
    config_manager: ConfigManager,
    thread_manager: Arc<ThreadManager>,
    startup_cwd: Option<PathBuf>,
    state: Mutex<CatalogState>,
}

#[derive(Clone, Copy)]
enum CatalogReload {
    Picker,
    All,
}

struct CatalogState {
    reload: Option<CatalogReload>,
    config: Arc<Config>,
    models_manager: SharedModelsManager,
}

impl ModelCatalog {
    pub(crate) fn new(
        config_manager: ConfigManager,
        startup_cwd: Option<PathBuf>,
        config: Arc<Config>,
        thread_manager: Arc<ThreadManager>,
    ) -> Self {
        let models_manager = thread_manager.get_models_manager();
        Self {
            config_manager,
            thread_manager,
            startup_cwd,
            state: Mutex::new(CatalogState {
                reload: None,
                config,
                models_manager,
            }),
        }
    }

    /// Reloads catalog configuration on the next read.
    pub(crate) async fn invalidate(&self) {
        self.state.lock().await.reload = Some(CatalogReload::All);
    }

    pub(crate) async fn invalidate_picker(&self, edited_provider: Option<&str>) {
        let mut state = self.state.lock().await;
        if edited_provider == Some(state.config.model_provider_id.as_str()) {
            state.reload = Some(CatalogReload::All);
        } else if state.reload.is_none() {
            state.reload = Some(CatalogReload::Picker);
        }
    }

    /// Reuses the active catalog when it can serve the named provider.
    pub(crate) async fn current_for_provider(
        &self,
        provider_id: &str,
    ) -> Option<(Arc<Config>, SharedModelsManager)> {
        {
            let state = self.state.lock().await;
            if state.reload.is_none() {
                return (state.config.model_provider_id == provider_id)
                    .then(|| (Arc::clone(&state.config), Arc::clone(&state.models_manager)));
            }
        }
        // A failed reload must not prevent the caller from resolving its explicit provider.
        let (config, manager) = self.current().await.ok()?;
        (config.model_provider_id == provider_id).then_some((config, manager))
    }

    #[expect(
        clippy::await_holding_invalid_type,
        reason = "catalog reloads are serialized with account invalidation; model fetching holds no lock"
    )]
    pub(crate) async fn current(&self) -> std::io::Result<(Arc<Config>, SharedModelsManager)> {
        let mut state = self.state.lock().await;
        if let Some(reload) = state.reload {
            // Keep the large config-loading future off callers' stacks.
            let loaded = Box::pin(
                self.config_manager
                    .load_startup_config(self.startup_cwd.clone()),
            )
            .await?;
            let StartupConfig {
                config: fresh,
                used_defaults,
            } = loaded;
            let config = match reload {
                CatalogReload::Picker if used_defaults => {
                    return Ok((Arc::clone(&state.config), Arc::clone(&state.models_manager)));
                }
                CatalogReload::Picker => {
                    // A picker edit must not adopt unrelated active endpoint or auth changes.
                    let mut config = state.config.as_ref().clone();
                    config.model_providers = fresh.model_providers;
                    config.model_providers.insert(
                        config.model_provider_id.clone(),
                        config.model_provider.clone(),
                    );
                    config.model_picker_visibility = fresh.model_picker_visibility;
                    config
                }
                CatalogReload::All => fresh,
            };
            if config.model_provider_id != state.config.model_provider_id
                || config.model_provider != state.config.model_provider
                || config.model_catalog != state.config.model_catalog
                || config.external_models != state.config.external_models
                || config.features.enabled(Feature::RuntimeAgentInstances)
                    != state
                        .config
                        .features
                        .enabled(Feature::RuntimeAgentInstances)
                || config.runtime_auth_mode != state.config.runtime_auth_mode
            {
                state.models_manager = self.thread_manager.models_manager_for_config(&config);
            }
            self.thread_manager.set_api_key_model_discovery_enabled(
                config.features.enabled(Feature::ApiKeyModelDiscovery),
            );
            state.config = Arc::new(config);
            // Try again on the next access so a temporary fallback cannot pin the provider.
            state.reload = used_defaults.then_some(reload);
        }
        Ok((Arc::clone(&state.config), Arc::clone(&state.models_manager)))
    }

    pub(crate) async fn current_for_default_catalog(
        &self,
    ) -> std::io::Result<(Arc<Config>, SharedModelsManager)> {
        let (config, models_manager) = self.current().await?;
        let requirements = self.config_manager.load_managed_requirements().await?;
        if requirements.allowed_model_providers
            != config
                .config_layer_stack
                .requirements_toml()
                .allowed_model_providers
        {
            // The previously cached default may no longer be allowed.
            self.invalidate().await;
            return self.current().await;
        }
        Ok((config, models_manager))
    }

    pub(crate) async fn list_models(
        &self,
        refresh_strategy: RefreshStrategy,
    ) -> std::io::Result<Vec<ModelPreset>> {
        let (config, models_manager) = self.current_for_default_catalog().await?;
        let models = self
            .list_models_from_snapshot(
                Arc::clone(&config),
                Arc::clone(&models_manager),
                refresh_strategy,
                /*provider_scope*/ None,
            )
            .await?;
        // The periodic worker also refreshes retained Work catalogs. Picker RPCs use
        // list_models_from_snapshot directly and do not wait on other originators.
        if refresh_strategy == RefreshStrategy::Online {
            models_manager
                .refresh_originator_catalogs(config.http_client_factory())
                .await;
        }
        Ok(models)
    }

    pub(crate) async fn list_models_from_snapshot(
        &self,
        config: Arc<Config>,
        models_manager: SharedModelsManager,
        refresh_strategy: RefreshStrategy,
        provider_scope: Option<&str>,
    ) -> std::io::Result<Vec<ModelPreset>> {
        // Keep the existing policy check even for a warm catalog. A policy
        // edit alone must not make the retained provider silently permissible.
        let requirements = self
            .config_manager
            .check_thread_model_provider(&config)
            .await?;
        let previous = config.config_layer_stack.requirements_toml();
        let route_config = if requirements.model_provider != previous.model_provider
            || requirements.model_providers != previous.model_providers
            || requirements.allowed_model_providers != previous.allowed_model_providers
            || requirements.chatgpt_base_url != previous.chatgpt_base_url
        {
            self.invalidate().await;
            Arc::new(match provider_scope {
                Some(provider) => {
                    self.config_manager
                        .load_non_project_config_with_provider(Some(provider))
                        .await?
                }
                None => {
                    self.config_manager
                        .load_latest_config(self.startup_cwd.clone())
                        .await?
                }
            })
        } else {
            Arc::clone(&config)
        };
        let (config, models_manager) = if route_config.model_provider_id != config.model_provider_id
            || route_config.model_provider != config.model_provider
            || route_config.chatgpt_base_url != config.chatgpt_base_url
        {
            let manager = self.thread_manager.temporary_models_manager_for_config(
                &route_config,
                &codex_models_manager::manager::ModelCatalogSettings::default(),
            );
            (Arc::clone(&route_config), manager)
        } else {
            (config, models_manager)
        };
        let mut catalog = models_manager
            .model_catalog_with_origins(refresh_strategy, config.http_client_factory())
            .await;
        let external_models = &config.external_models;
        let active_has_bound_catalog = config.has_bound_model_catalog(&config.model_provider_id);
        // Gemini's own list has no other destinations, so the unscoped picker adds them.
        if provider_scope.is_none()
            && active_has_bound_catalog
            && config.model_provider.wire_api == WireApi::GeminiInteractions
            && config.model_catalog.is_none()
        {
            for model in codex_models_manager::bundled_models() {
                if catalog.iter().all(|entry| entry.slug != model.slug) {
                    catalog.push(CatalogModel {
                        model: model.clone().into(),
                        origin: ModelOrigin::Bundled,
                    });
                }
            }
        }
        // OpenAI's picker also exposes external routes. A bound provider selected
        // explicitly supplies only its own routes, not the OpenAI/global picker.
        let bound_scope = provider_scope.filter(|id| config.has_bound_model_catalog(id));
        catalog.retain(|entry| {
            let model = entry.slug.as_str();
            if NativeRuntime::for_model(model).is_some() {
                return bound_scope.is_none() && requirements.check_native_model(model).is_ok();
            }
            let provider = if let Some(id) = external_models.provider_for_model(model) {
                if bound_scope.is_some_and(|scope| scope != id) {
                    return false;
                }
                let Ok(provider) = route_config.resolve_catalog_model_provider(id) else {
                    return false;
                };
                provider
            } else {
                // A generic bundled fallback is not a catalog for a bound third-party provider.
                if active_has_bound_catalog && entry.origin == ModelOrigin::Bundled {
                    return false;
                }
                &config.model_provider
            };
            !provider.is_removed_cloud_provider()
                && provider.api_key().is_ok()
                && (provider.wire_api != WireApi::GeminiInteractions
                    || provider.build_header_map().is_ok())
        });
        // Preserve first-party display order ahead of bundled entries, which keep
        // the manager's priority order. Configured and third-party catalogs use priority.
        let use_catalog_order = config.model_provider_id == OPENAI_PROVIDER_ID
            && (config.model_provider.supports_codex_backend_routes()
                || config.model_provider.model_catalog_url.is_some());
        let positions = use_catalog_order.then(|| {
            catalog
                .iter()
                .filter(|entry| entry.origin == ModelOrigin::Provider)
                .enumerate()
                .map(|(index, entry)| (entry.slug.clone(), index))
                .collect::<HashMap<_, _>>()
        });
        let models = catalog
            .into_iter()
            .map(|entry| {
                let mut model = Arc::unwrap_or_clone(entry.model);
                if let Some(visible) = route_config.model_picker_visibility.get(&model.slug) {
                    model.visibility = if *visible {
                        ModelVisibility::List
                    } else {
                        ModelVisibility::Hide
                    };
                }
                model
            })
            .collect();
        let mut presets = models_manager.build_available_models(models);
        if let Some(default) = presets.iter().find(|preset| preset.is_default)
            && !config.allows_implicit_model(&default.model)
        {
            let mut eligible = presets
                .iter()
                .enumerate()
                .filter(|(_, preset)| config.allows_implicit_model(&preset.model));
            let default_index = eligible
                .clone()
                .find(|(_, preset)| preset.show_in_picker)
                .or_else(|| eligible.next())
                .map(|(index, _)| index);
            for (index, preset) in presets.iter_mut().enumerate() {
                preset.is_default = Some(index) == default_index;
            }
        }
        for preset in &mut presets {
            let text_only = match NativeRuntime::for_model(&preset.model) {
                Some((runtime, _)) => runtime == NativeRuntime::Agy,
                None => {
                    external_models
                        .provider_for_model(&preset.model)
                        .and_then(|id| route_config.resolve_catalog_model_provider(id).ok())
                        .unwrap_or(&config.model_provider)
                        .wire_api
                        != WireApi::Responses
                }
            };
            if text_only {
                preset.input_modalities = vec![InputModality::Text];
            }
        }
        if let Some(positions) = positions {
            // The manager has filtered the models and marked the default using priority.
            presets
                .sort_by_key(|preset| positions.get(&preset.model).copied().unwrap_or(usize::MAX));
        }
        Ok(presets)
    }
}
