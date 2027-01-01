//! Fetch picker models without blocking the event loop and keep new-thread defaults in sync.

use super::AppServerSession;
use super::ThreadParamsMode;
use super::model_preset_from_api_model;
use crate::app_event::AppEvent;
use crate::app_event_sender::AppEventSender;
use crate::model_catalog::ModelCatalog;
use codex_app_server_client::AppServerRequestHandle;
use codex_app_server_client::TypedRequestError;
use codex_app_server_protocol::ClientRequest;
use codex_app_server_protocol::ModelListParams;
use codex_app_server_protocol::ModelListResponse;
use codex_app_server_protocol::OpenaiBillingMode;
use codex_app_server_protocol::RequestId;
use codex_app_server_protocol::ThreadOpenaiBillingParams;
use codex_app_server_protocol::ThreadOpenaiBillingResponse;
use codex_models_manager::ExternalModels;
use codex_protocol::ThreadId;
use codex_protocol::config_types::ExternalModelRoute;
use codex_protocol::openai_models::ModelPreset;
use futures::FutureExt;
use serde::Deserialize;
use serde_json::Map;
use serde_json::Value;
use std::collections::BTreeMap;
use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::time::Instant;
use uuid::Uuid;

#[derive(Default)]
pub(super) struct StartupModels {
    pub(super) provider: Option<String>,
    pub(super) models: Vec<ModelPreset>,
}

#[derive(Clone, Copy)]
pub(crate) enum ModelQuery<'a> {
    Initial,
    Refresh,
    Background {
        target: &'a str,
        supports_selector: bool,
    },
}

pub(super) async fn startup_list(
    mode: ThreadParamsMode,
    handle: AppServerRequestHandle,
    request_id: RequestId,
    server_version: Option<&str>,
    launch_provider: Option<String>,
) -> Result<StartupModels, TypedRequestError> {
    if mode == ThreadParamsMode::Cloud {
        // Cloud supplies the model on activation. Discover choices after activation.
        return Ok(StartupModels::default());
    }
    // Bind the list to the ID from this bootstrap, even if the default changes mid-request.
    let explicit = launch_provider.is_some();
    if let Some(provider) = startup_catalog_provider(&handle, server_version, launch_provider).await
    {
        match list(
            mode,
            handle.clone(),
            request_id.clone(),
            Some(provider.clone()),
            ModelQuery::Initial,
            /*timeout*/ None,
        )
        .await
        {
            Ok(models) => {
                return Ok(StartupModels {
                    provider: Some(provider),
                    models,
                });
            }
            Err(TypedRequestError::Server { source, .. }) if source.code == -32602 => {}
            Err(err) => return Err(err),
        }
    }
    // An unscoped catalog may belong to a different provider. OSS launches
    // already carry a model, so they can start without catalog metadata.
    if explicit {
        return Ok(StartupModels::default());
    }
    let models = list(
        mode,
        handle,
        request_id,
        /*model_provider*/ None,
        ModelQuery::Initial,
        /*timeout*/ None,
    )
    .await?;
    Ok(StartupModels {
        provider: None,
        models,
    })
}

pub(super) fn supports_model_provider_selector(server_version: Option<&str>) -> bool {
    // Even 0.168 supports modelProvider/list but silently ignores the selector.
    server_version
        .and_then(|version| semver::Version::parse(version).ok())
        .is_some_and(|version| version >= semver::Version::new(0, 169, 0))
}

async fn startup_catalog_provider(
    handle: &AppServerRequestHandle,
    server_version: Option<&str>,
    launch_provider: Option<String>,
) -> Option<String> {
    if !supports_model_provider_selector(server_version) {
        return None;
    }
    if launch_provider.is_some() {
        return launch_provider;
    }
    let page = tokio::time::timeout(
        std::time::Duration::from_secs(/*secs*/ 2),
        crate::app::provider::rpc::list_providers(handle),
    )
    .await
    .ok()?
    .ok()?;
    Some(page.default_provider_id)
}

impl AppServerSession {
    #[tracing::instrument(skip_all)]
    pub(crate) async fn thread_openai_billing(
        &mut self,
        thread_id: ThreadId,
        mode: Option<OpenaiBillingMode>,
    ) -> color_eyre::Result<ThreadOpenaiBillingResponse> {
        let request = ClientRequest::ThreadOpenaiBilling {
            request_id: self.next_request_id(),
            params: ThreadOpenaiBillingParams {
                version: 1,
                thread_id: thread_id.to_string(),
                mode,
            },
        };
        let response: ThreadOpenaiBillingResponse =
            self.request_handle.request_typed(request).await?;
        color_eyre::eyre::ensure!(response.version == 1, "unsupported OpenAI billing version");
        Ok(response)
    }

    pub(crate) fn external_model_routes(
        &self,
        config: Option<&codex_app_server_protocol::Config>,
    ) -> color_eyre::Result<Arc<ExternalModels>> {
        if self.thread_params_mode != ThreadParamsMode::Remote {
            return Ok(Arc::default());
        }
        let Some(models) = config.and_then(|config| config.additional.get("external_models"))
        else {
            return Ok(Arc::default());
        };
        let routes = BTreeMap::<String, Map<String, Value>>::deserialize(models)?
            .into_iter()
            .filter_map(|(model, mut fields)| {
                // Older servers may still return metadata fields alongside routes.
                fields.retain(|key, _| key == "model_provider");
                (!fields.is_empty()).then(|| {
                    ExternalModelRoute::deserialize(Value::Object(fields))
                        .map(|route| (model, route))
                })
            })
            .collect::<Result<BTreeMap<_, _>, _>>()?;
        ExternalModels::from_config(&routes)
            .map(Arc::new)
            .map_err(|error| color_eyre::eyre::eyre!("Could not read server model routes: {error}"))
    }

    pub(crate) async fn read_external_model_routes(
        &self,
    ) -> color_eyre::Result<Arc<ExternalModels>> {
        if self.thread_params_mode != ThreadParamsMode::Remote {
            return Ok(Arc::default());
        }
        let response = crate::config_update::read_effective_config_if_supported(
            self.request_handle(),
            self.remote_cwd_override().unwrap_or(Path::new(".")),
        )
        .await?;
        self.external_model_routes(response.as_ref().map(|response| &response.config))
    }

    pub(crate) fn persistent_available_for_new_chat(
        &self,
        config: &super::Config,
        provider: &str,
        model: Option<&str>,
        catalog: Option<&crate::model_catalog::ModelCatalog>,
    ) -> bool {
        if self.thread_params_mode == ThreadParamsMode::Cloud
            || self.catalog_override.as_deref() != config.model_catalog.as_ref()
        {
            return false;
        }
        // The session only tracks the bootstrap provider. The picker also caches
        // models for other providers visited on this backend.
        let (models, default_model) = if self.catalog_provider.as_deref() == Some(provider) {
            (
                self.available_models.as_slice(),
                self.default_model.as_deref(),
            )
        } else if let Some(catalog) = catalog
            && catalog.backend == Some(self.backend_id())
        {
            let models = catalog.models_for(&Some(provider.to_owned()));
            let default = models.iter().find(|m| m.is_default).or(models.first());
            (models, default.map(|m| m.model.as_str()))
        } else {
            return false;
        };
        let routes = if self.thread_params_mode == ThreadParamsMode::Remote
            && let Some(catalog) = catalog.filter(|c| c.backend == Some(self.backend_id()))
        {
            &catalog.external_models
        } else {
            &config.external_models
        };
        crate::model_catalog::migrate_goals_for_new_chat(
            models,
            model.or(default_model),
            provider,
            routes,
        )
    }

    pub(crate) fn invalidate_provider_models(&mut self, provider: &str) {
        if self
            .catalog_provider
            .as_deref()
            .is_none_or(|id| id == provider)
        {
            self.set_available_models(Vec::new());
            // The picker may be showing a different provider. Refresh the known
            // bootstrap provider independently, without making /new wait for it.
            if let Some(provider) = self.catalog_provider.clone() {
                let (request, refresh) = list(
                    self.thread_params_mode,
                    self.request_handle(),
                    self.next_request_id(),
                    Some(provider),
                    ModelQuery::Refresh,
                    Some(Duration::from_secs(/*secs*/ 10)),
                )
                .remote_handle();
                tokio::spawn(request);
                self.catalog_refresh = Some(refresh);
            }
        }
    }

    pub(crate) fn set_available_models(&mut self, models: Vec<ModelPreset>) {
        // Drop the older reply on another edit, account change or picker update.
        self.catalog_refresh = None;
        self.default_model = models
            .iter()
            .find(|model| model.is_default)
            .or(models.first())
            .map(|model| model.model.clone());
        self.available_models = models;
    }

    pub(crate) fn fetch_models(
        &mut self,
        request_id: Uuid,
        catalog: &ModelCatalog,
        timeout: Option<Duration>,
        app_event_tx: AppEventSender,
    ) {
        let provider = catalog.provider();
        // Account updates invalidate the session's new-chat defaults. During a routing
        // refresh only the selected provider's cache survives, and it may not be ours.
        if self.available_models.is_empty()
            && provider.is_some()
            && provider == self.catalog_provider.as_deref()
            && catalog.backend == Some(self.backend_id())
            && !catalog.models().is_empty()
            && !catalog.provider_may_have_changed()
        {
            self.set_available_models(catalog.models().to_vec());
        }
        if self.has_daemon_provider_override() && provider.is_none() {
            app_event_tx.send(AppEvent::ModelsLoaded {
                request_id,
                result: Ok(Vec::new()),
            });
            return;
        }
        // Picker refreshes must not replace a usable catalog with a prefix.
        // Account refreshes clear stale program metadata before blocking a turn.
        let query = if catalog.models().is_empty()
            || (!catalog.retained_for_routing
                && timeout.is_some()
                && catalog
                    .models()
                    .iter()
                    .all(|model| model.available_access_programs.is_none()))
        {
            ModelQuery::Initial
        } else {
            ModelQuery::Refresh
        };
        let models = list(
            self.thread_params_mode,
            self.request_handle(),
            RequestId::String(format!("model-list-{request_id}")),
            provider
                .filter(|_| self.thread_params_mode != ThreadParamsMode::Cloud)
                .map(str::to_owned),
            query,
            timeout,
        );
        tokio::spawn(async move {
            let result = models.await.map_err(|err| err.to_string());
            app_event_tx.send(AppEvent::ModelsLoaded { request_id, result });
        });
    }

    pub(crate) fn fetch_switch_models(
        &self,
        id: Uuid,
        provider: Option<String>,
        app_event_tx: AppEventSender,
    ) {
        let handle = self.request_handle();
        tokio::spawn(async move {
            match list_models(
                &handle,
                RequestId::String(format!("model-list-{id}")),
                provider.clone(),
                ModelQuery::Refresh,
                Some(Duration::from_secs(/*secs*/ 10)),
            )
            .await
            {
                Ok(models) => {
                    app_event_tx.send(AppEvent::SwitchModelsLoaded {
                        request_id: id,
                        provider,
                        models,
                    });
                }
                // The next /model tries again. The bound provider's models remain usable.
                Err(error) => tracing::warn!(%error, "failed to load models from other providers"),
            }
        });
    }
}

async fn list(
    mode: ThreadParamsMode,
    request_handle: AppServerRequestHandle,
    request_id: RequestId,
    model_provider: Option<String>,
    query: ModelQuery<'_>,
    timeout: Option<Duration>,
) -> Result<Vec<ModelPreset>, TypedRequestError> {
    match list_models(&request_handle, request_id, model_provider, query, timeout).await {
        // Older Cloud servers do not expose model discovery. Preserve their startup behavior.
        Err(error) if mode == ThreadParamsMode::Cloud && super::is_method_not_found(&error) => {
            Ok(Vec::new())
        }
        result => result,
    }
}

/// Include later pages and hidden models when looking up the programs for a turn.
pub(crate) async fn list_models(
    handle: &AppServerRequestHandle,
    mut request_id: RequestId,
    model_provider: Option<String>,
    query: ModelQuery<'_>,
    timeout: Option<Duration>,
) -> Result<Vec<ModelPreset>, TypedRequestError> {
    // An older remote can silently return a different provider's catalog.
    // Let automatic turns use server defaults without guessing a program.
    if let ModelQuery::Background {
        supports_selector: false,
        ..
    } = query
    {
        return Err(TypedRequestError::Transport {
            method: "model/list".into(),
            source: std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "The connected server cannot confirm the model provider",
            ),
        });
    }
    let mut models = Vec::new();
    let mut cursor = None;
    let mut seen = HashSet::new();
    // Share one refresh budget across all pages. Expiry on a later page
    // follows the same rules as any other discovery failure.
    let mut deadline = timeout.map(|timeout| Instant::now() + timeout);
    loop {
        let request = handle.request_typed(ClientRequest::ModelList {
            request_id,
            params: ModelListParams {
                cursor,
                limit: None,
                include_hidden: Some(true),
                model_provider: model_provider.clone(),
            },
        });
        let response = match deadline {
            Some(deadline) => tokio::time::timeout_at(deadline, request)
                .await
                .unwrap_or_else(|_| {
                    Err(TypedRequestError::Transport {
                        method: "model/list".into(),
                        source: std::io::Error::new(
                            std::io::ErrorKind::TimedOut,
                            "Model discovery timed out",
                        ),
                    })
                }),
            None => request.await,
        };
        let page: ModelListResponse = match response {
            Ok(page) => page,
            // A later discovery failure should not prevent startup with the
            // same models a first-page-only client would have received.
            Err(_) if !seen.is_empty() && matches!(query, ModelQuery::Initial) => {
                return Ok(models);
            }
            Err(error) => return Err(error),
        };
        let repeated = page
            .next_cursor
            .as_ref()
            .is_some_and(|next| !seen.insert(next.clone()));
        if let ModelQuery::Background { target, .. } = query {
            // We only need this model. Its programs are usable even if the
            // cursor for the following page is broken.
            if let Some(model) = page.data.into_iter().find(|model| model.model == target) {
                return Ok(vec![model_preset_from_api_model(model)]);
            }
        } else if !repeated {
            // A server that ignores the cursor can return the same page twice.
            models.extend(page.data.into_iter().map(model_preset_from_api_model));
        }
        if repeated {
            if matches!(query, ModelQuery::Initial) {
                return Ok(models);
            }
            return Err(TypedRequestError::Transport {
                method: "model/list".into(),
                source: std::io::Error::other("repeated model list cursor"),
            });
        }
        let Some(next) = page.next_cursor else {
            return Ok(models);
        };
        // Keep the caller's deadline across pages. For callers without one,
        // start a shared timeout before fetching the first follow-up page.
        deadline.get_or_insert_with(|| Instant::now() + Duration::from_secs(/*secs*/ 5));
        cursor = Some(next);
        request_id = RequestId::String(format!("model-list-{}", Uuid::new_v4()));
    }
}

#[cfg(test)]
#[path = "models_tests.rs"]
mod tests;
