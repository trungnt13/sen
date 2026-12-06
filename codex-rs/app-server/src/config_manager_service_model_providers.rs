//! Projects safe provider summaries and shares field editability policy with provider writes.

use super::ConfigManager;
use super::ConfigManagerError;
use super::TomlValue;
use codex_app_server_protocol::ConfigWriteErrorCode;
use codex_app_server_protocol::ConfigWriteResponse;
use codex_app_server_protocol::GatewayAuth;
use codex_app_server_protocol::MergeStrategy;
use codex_app_server_protocol::ModelProviderDefaultSetParams;
use codex_app_server_protocol::ModelProviderListParams;
use codex_app_server_protocol::ModelProviderListResponse;
use codex_app_server_protocol::ModelProviderSummary;
use codex_app_server_protocol::ProviderSettings;
use codex_config::ConfigLayerEntry;
use codex_config::ConfigLayerStack;
use codex_config::LoaderOverrides;
use codex_model_provider_info::LMSTUDIO_OSS_PROVIDER_ID;
use codex_model_provider_info::ModelProviderInfo;
use codex_model_provider_info::OLLAMA_OSS_PROVIDER_ID;
use codex_model_provider_info::OPENAI_PROVIDER_ID;
use codex_model_provider_info::built_in_model_providers;
use codex_model_provider_info::catalog_model_provider_defaults;
use codex_model_provider_info::is_removed_cloud_provider_id;
use codex_model_provider_info::is_removed_cloud_provider_name;
use codex_model_provider_info::uses_builtin_auth;
use std::collections::BTreeSet;

const PROVIDER_TABLES: [&str; 2] = ["model_providers", "sen_model_providers"];

pub(super) fn configured_provider<'a>(
    config: &'a TomlValue,
    id: &str,
) -> Option<(&'static str, &'a TomlValue)> {
    PROVIDER_TABLES
        .into_iter()
        .find_map(|table| Some((table, config.get(table)?.get(id)?)))
}

fn string_field(config: Option<&TomlValue>, key: &str) -> Option<String> {
    config?.get(key)?.as_str().map(str::to_owned)
}

pub(super) fn has_external_auth(config: &TomlValue) -> bool {
    config
        .get("base_url")
        .and_then(TomlValue::as_str)
        .and_then(|value| url::Url::parse(value).ok())
        .is_some_and(|url| {
            !url.username().is_empty() || url.password().is_some() || url.query().is_some()
        })
        || ["auth", "gateway_oauth", "aws", "experimental_bearer_token"]
            .iter()
            .any(|key| config.get(key).is_some())
        || config
            .get("requires_openai_auth")
            .and_then(TomlValue::as_bool)
            == Some(true)
        || ["http_headers", "env_http_headers", "query_params"]
            .iter()
            .filter_map(|key| config.get(key)?.as_table())
            .any(|headers| !headers.is_empty())
}

pub(super) fn valid_endpoint(value: &str) -> bool {
    url::Url::parse(value).is_ok_and(|url| {
        matches!(url.scheme(), "http" | "https")
            && url.has_host()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
    })
}

impl ConfigManager {
    pub(crate) async fn model_provider_default_set(
        &self,
        params: ModelProviderDefaultSetParams,
    ) -> Result<ConfigWriteResponse, ConfigManagerError> {
        let provider_id = params.provider_id;
        if is_removed_cloud_provider_id(&provider_id) {
            return Err(ConfigManagerError::write(
                ConfigWriteErrorCode::ConfigValidationError,
                format!("Model provider `{provider_id}` is not supported in SEN."),
            ));
        }
        let layers = self
            .load_thread_agnostic_config()
            .await
            .map_err(|err| ConfigManagerError::io("failed to read providers", err))?;
        let user_layer =
            writable_user_layer(&layers, self.loader_overrides()).ok_or_else(|| {
                ConfigManagerError::write(
                    ConfigWriteErrorCode::ConfigLayerReadonly,
                    "The user configuration is not writable.",
                )
            })?;
        let effective = layers.effective_config();
        let configured =
            configured_provider(&effective, &provider_id).map(|(_, provider)| provider);
        if string_field(configured, "name")
            .as_deref()
            .is_some_and(is_removed_cloud_provider_name)
        {
            return Err(ConfigManagerError::write(
                ConfigWriteErrorCode::ConfigValidationError,
                format!("Model provider `{provider_id}` is not supported in SEN."),
            ));
        }
        if configured.is_none()
            && !catalog_model_provider_defaults().contains_key(provider_id.as_str())
            && !built_in_model_providers(/*openai_base_url*/ None).contains_key(&provider_id)
        {
            super::check_provider_selection(&layers, &provider_id)?;
            return Err(ConfigManagerError::write(
                ConfigWriteErrorCode::ConfigValidationError,
                format!("Model provider `{provider_id}` is not configured."),
            ));
        }
        let user_path = self
            .user_config_path()
            .map_err(|err| ConfigManagerError::io("failed to resolve user config path", err))?;
        self.persist_user_edits(
            &layers,
            user_layer,
            user_path,
            vec![(
                "model_provider".into(),
                provider_id.into(),
                MergeStrategy::Replace,
            )],
        )
        .await
    }

    pub(crate) async fn model_provider_list(
        &self,
        _params: ModelProviderListParams,
    ) -> Result<ModelProviderListResponse, ConfigManagerError> {
        let layers = self
            .load_thread_agnostic_config()
            .await
            .map_err(|e| ConfigManagerError::io("failed to read providers", e))?;
        let effective = layers.effective_config();
        super::parse_config(effective.clone())?;
        let builtins = built_in_model_providers(/*openai_base_url*/ None);
        let writable_user_layer = writable_user_layer(&layers, self.loader_overrides());
        let default_id = layers
            .required_model_provider()
            .or_else(|| effective.get("model_provider").and_then(TomlValue::as_str))
            .unwrap_or(OPENAI_PROVIDER_ID);
        let selection_layer = layers
            .layers_high_to_low()
            .find(|layer| layer.config.get("model_provider").is_some());
        let can_change_default = layers.required_model_provider().is_none()
            && writable_user_layer.is_some_and(|user| {
                selection_layer
                    .is_none_or(|layer| layer.name.precedence() <= user.name.precedence())
            });
        let catalog_defaults = catalog_model_provider_defaults();
        let ids: BTreeSet<_> = PROVIDER_TABLES
            .into_iter()
            .filter_map(|table| effective.get(table)?.as_table())
            .flat_map(|table| table.keys().map(String::as_str))
            .chain([OPENAI_PROVIDER_ID])
            .chain(catalog_defaults.keys().copied())
            // Local OSS built-ins cannot have configured provider tables.
            .filter(|id| {
                !matches!(*id, OLLAMA_OSS_PROVIDER_ID | LMSTUDIO_OSS_PROVIDER_ID)
                    && !is_removed_cloud_provider_id(id)
                    && !string_field(
                        configured_provider(&effective, id).map(|(_, provider)| provider),
                        "name",
                    )
                    .as_deref()
                    .is_some_and(is_removed_cloud_provider_name)
            })
            .filter(|id| layers.requirements_toml().allows_model_provider(id))
            .collect();
        let data = ids
            .into_iter()
            .map(|id| {
                let provider_config =
                    configured_provider(&effective, id).map(|(_, provider)| provider);
                let builtin = builtins.get(id).or_else(|| {
                    catalog_defaults
                        .get(id)
                        .filter(|_| provider_config.is_none())
                });
                summarize_provider(
                    id,
                    provider_config,
                    builtin,
                    &effective,
                    &layers,
                    writable_user_layer,
                )
            })
            .collect();
        Ok(ModelProviderListResponse {
            data,
            default_provider_id: default_id.to_owned(),
            can_change_default,
        })
    }
}

pub(super) fn summarize_provider(
    id: &str,
    config: Option<&TomlValue>,
    builtin: Option<&ModelProviderInfo>,
    effective: &TomlValue,
    layers: &ConfigLayerStack,
    writable_user_layer: Option<&ConfigLayerEntry>,
) -> ModelProviderSummary {
    let display_name = match builtin {
        Some(provider) => &provider.name,
        None => config.and_then(|c| c.get("name")?.as_str()).unwrap_or(id),
    };
    let builtin_auth = uses_builtin_auth(display_name);
    let requires_rename = builtin.is_none() && (display_name.trim().is_empty() || builtin_auth);
    let external_auth = builtin_auth
        || config.is_some_and(has_external_auth)
        || builtin.is_some_and(|provider| provider.env_http_headers.is_some());
    let base_url = if id == OPENAI_PROVIDER_ID {
        effective.get("openai_base_url")
    } else {
        config.and_then(|config| config.get("base_url"))
    }
    .and_then(TomlValue::as_str)
    .or_else(|| builtin.and_then(|provider| provider.base_url.as_deref()))
    .filter(|url| valid_endpoint(url))
    .map(str::to_owned);
    let settings = match id {
        OPENAI_PROVIDER_ID => ProviderSettings::OpenAi,
        _ => {
            let env_key = string_field(config, "env_key")
                .or_else(|| builtin.and_then(|provider| provider.env_key.clone()));
            let auth = if external_auth {
                GatewayAuth::ExternallyConfigured { env_key }
            } else if let Some(env_key) = env_key {
                GatewayAuth::EnvironmentVariable { env_key }
            } else {
                GatewayAuth::None
            };
            ProviderSettings::CustomGateway { auth }
        }
    };
    let table = configured_provider(effective, id).map_or("model_providers", |(table, _)| table);
    let can_edit = builtin.is_none()
        && ["name", "base_url", "env_key"].into_iter().any(|field| {
            (field == "name" || !requires_rename)
                && (field != "env_key" || !external_auth)
                && field_is_writable(layers, writable_user_layer, table, id, field)
        });
    ModelProviderSummary {
        id: id.to_owned(),
        name: display_name.to_owned(),
        can_edit,
        base_url,
        settings,
    }
}

pub(super) fn writable_user_layer<'a>(
    layers: &'a ConfigLayerStack,
    overrides: &LoaderOverrides,
) -> Option<&'a ConfigLayerEntry> {
    layers
        .get_active_user_layer()
        .filter(|user| !user.is_disabled() && !overrides.ignore_user_config)
}

pub(super) fn field_is_writable(
    layers: &ConfigLayerStack,
    writable_user_layer: Option<&ConfigLayerEntry>,
    table: &str,
    id: &str,
    field: &str,
) -> bool {
    let Some(user) = writable_user_layer else {
        return false;
    };
    if layers.requirements_toml().allowed_model_providers.is_some()
        || id.is_empty()
        || layers
            .requirements_toml()
            .model_providers
            .as_ref()
            .is_some_and(|providers| providers.contains_key(id))
    {
        return false;
    }

    !layers.layers_high_to_low().any(|layer| {
        layer.name.precedence() > user.name.precedence()
            && layer
                .config
                .get(table)
                .and_then(|providers| providers.get(id))
                .and_then(|provider| provider.get(field))
                .is_some()
    })
}
