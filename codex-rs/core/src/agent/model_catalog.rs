//! Selects advertised model choices without restricting runtime model access.

use super::child_config::MAX_SPAWN_AGENT_MODEL_OVERRIDES;
use super::child_config::model_supports_multi_agent_backend;
use crate::config::Config;
use crate::config::SubagentModelRoute;
use codex_features::Feature;
use codex_models_manager::bundled_model;
use codex_models_manager::manager::ModelsManager;
use codex_protocol::openai_models::ModelInfo;
use codex_protocol::openai_models::ModelPreset;
use codex_protocol::openai_models::NativeRuntime;
use codex_protocol::protocol::MultiAgentVersion;
use std::collections::HashMap;
use std::collections::HashSet;
use std::sync::Arc;

pub(crate) fn advertised_models<'a>(
    models: &'a [ModelPreset],
    version: MultiAgentVersion,
    configured: Option<&[String]>,
) -> Result<Vec<&'a ModelPreset>, String> {
    if version.uses_v2_runtime()
        && let Some(configured) = configured
    {
        let mut selected = Vec::new();
        for id in configured {
            let model = models
                .iter()
                .find(|model| model.model == *id && model_supports_multi_agent_backend(model, version))
                .ok_or_else(|| {
                    let id = id.chars().take(128).collect::<String>();
                    format!(
                        "Invalid subagent_model_list: model `{id}` is not loaded or does not support spawning."
                    )
                })?;
            if !selected.contains(&model) {
                selected.push(model);
            }
        }
        selected.truncate(MAX_SPAWN_AGENT_MODEL_OVERRIDES);
        return Ok(selected);
    }
    Ok(models
        .iter()
        .filter(|model| model.show_in_picker)
        .filter(|model| model_supports_multi_agent_backend(model, version))
        .take(MAX_SPAWN_AGENT_MODEL_OVERRIDES)
        .collect())
}

pub(crate) const DEFAULT_SUBAGENT_WINDOW: i64 = 272_000;

pub(crate) fn default_child_window(model: &ModelInfo) -> Option<i64> {
    // A default budget must not expand a small model or invent unknown capacity.
    model
        .resolved_context_window()
        .map(|window| model.clamp_context_window(window.min(DEFAULT_SUBAGENT_WINDOW)))
}

pub(crate) const CONTEXT_WINDOW_SCOPE: &str = "Context windows in tokens, before role overrides.";

pub(crate) fn subagent_catalog_enabled(config: &Config, version: MultiAgentVersion) -> bool {
    version.uses_v2_runtime()
        && (config.include_model_catalog_in_spawn_agent_list
            || config.multi_agent_v2.subagent_model_list.is_some()
            || config.features.enabled(Feature::ModelCatalogLookup))
        && config.multi_agent_v2.expose_spawn_agent_model_overrides
        && !config.multi_agent_v2.disable_native_tools
}

/// Tool lookup uses the merged catalog even when the host supplies the spawn tool.
pub(crate) enum SubagentCatalogUse {
    Turn,
    Lookup,
}

pub(crate) fn turn_model_catalog(
    manager: &dyn ModelsManager,
    mut active_models: Vec<ModelInfo>,
    base_catalog: Option<(&dyn ModelsManager, Vec<ModelInfo>)>,
    config: &Config,
    parent_model: &str,
    version: MultiAgentVersion,
    catalog_use: SubagentCatalogUse,
) -> (Vec<ModelPreset>, Arc<HashMap<String, String>>) {
    let base_provider = base_catalog
        .as_ref()
        .and_then(|_| config.subagent_base_provider())
        .map(|(id, _)| id);
    active_models.retain(
        |info| match config.resolve_subagent_model_route(&info.slug) {
            Ok(SubagentModelRoute::Provider(id)) => Some(id) != base_provider,
            Ok(SubagentModelRoute::NativeRuntime) => !info.slug.starts_with("agy/"),
            Ok(SubagentModelRoute::BaseProvider(_)) | Err(_) => false,
        },
    );
    if matches!(catalog_use, SubagentCatalogUse::Turn) && !subagent_catalog_enabled(config, version)
    {
        return (
            manager.build_available_models(active_models),
            Arc::default(),
        );
    }

    let mut base_catalog = base_catalog;
    if let Some((_, base_models)) = &mut base_catalog {
        let active_ids: HashSet<_> = active_models
            .iter()
            .map(|info| info.slug.as_str())
            .collect();
        base_models.retain(
            |info| match config.resolve_subagent_model_route(&info.slug) {
                Ok(SubagentModelRoute::BaseProvider(_)) => true,
                Ok(SubagentModelRoute::Provider(id)) => Some(id) == base_provider,
                Ok(SubagentModelRoute::NativeRuntime) => {
                    !info.slug.starts_with("agy/") && !active_ids.contains(info.slug.as_str())
                }
                Err(_) => false,
            },
        );
    }
    let metadata = active_models
        .iter()
        .chain(base_catalog.iter().flat_map(|(_, models)| models))
        .map(|info| {
            let window = info.usable_context_window_with_override(configured_window(config, info));
            (info.slug.clone(), (info.priority, window))
        })
        .collect::<HashMap<_, _>>();
    let mut presets = manager.build_available_models(active_models);
    if let Some((base_manager, base_models)) = base_catalog {
        presets.extend(base_manager.build_available_models(base_models));
        presets.sort_by_key(|model| metadata.get(&model.model).map(|(priority, _)| *priority));
        ModelPreset::mark_default_by_picker_visibility(&mut presets);
    }
    if matches!(catalog_use, SubagentCatalogUse::Turn)
        && !config.include_model_catalog_in_spawn_agent_list
        && !config.features.enabled(Feature::ModelCatalogLookup)
    {
        return (presets, Arc::default());
    }
    let details = advertised_models(
        &presets,
        version,
        config.multi_agent_v2.subagent_model_list.as_deref(),
    )
    .unwrap_or_default()
    .into_iter()
    .map(|model| {
        let id = &model.model;
        let route = config.resolve_subagent_model_route(id).ok();
        let mut label = resolved_context_window_label(
            config,
            id,
            metadata.get(id).and_then(|(_, window)| *window),
            base_provider,
            route,
        );
        let supports_full_history = route.is_some_and(|route| {
            let child_provider = match route {
                SubagentModelRoute::Provider(id) | SubagentModelRoute::BaseProvider(id) => id,
                SubagentModelRoute::NativeRuntime => config.model_provider_id.as_str(),
            };
            config.supports_full_history_spawn(parent_model, id, child_provider)
        });
        if !supports_full_history {
            label.push_str(" `fork_turns=\"all\"` unsupported; use `none`.");
        }
        (id.clone(), label)
    })
    .collect();
    (presets, Arc::new(details))
}

fn configured_window(config: &Config, model: &ModelInfo) -> Option<i64> {
    config
        .subagent_model_context_windows
        .get(&model.slug)
        .copied()
        .or_else(|| config.inherited_subagent_context_window())
        .or_else(|| {
            if config
                .features
                .enabled(Feature::SubagentDefaultContextLimits)
            {
                model.resolved_context_window()
            } else {
                default_child_window(model)
            }
        })
}

pub(crate) fn model_catalog_details<'a>(details: &'a HashMap<String, String>, id: &str) -> &'a str {
    details.get(id).map_or("Context: unknown.", String::as_str)
}

fn resolved_context_window_label(
    config: &Config,
    model: &str,
    active_window: Option<i64>,
    base_provider: Option<&str>,
    route: Option<SubagentModelRoute<'_>>,
) -> String {
    match route {
        Some(SubagentModelRoute::NativeRuntime) => match NativeRuntime::for_model(model) {
            Some((NativeRuntime::ClaudeCode, _)) => {
                match config.subagent_model_context_windows.get(model) {
                    Some(tokens) => format!("Claude auto-compaction setting: {tokens}."),
                    None if config
                        .features
                        .enabled(Feature::SubagentDefaultContextLimits) =>
                    {
                        "Context: runtime-managed.".to_string()
                    }
                    None => format!("Claude auto-compaction setting: {DEFAULT_SUBAGENT_WINDOW}."),
                }
            }
            Some((NativeRuntime::CursorAgent, _)) => "Context: runtime-managed.".to_string(),
            Some((NativeRuntime::Agy, _)) | None => "Context: unknown.".to_string(),
        },
        Some(SubagentModelRoute::Provider(provider_id))
            if provider_id != config.model_provider_id
                && Some(provider_id) != base_provider
                && config.model_catalog.is_none() =>
        {
            let tokens = if config
                .resolve_catalog_model_provider(provider_id)
                .is_ok_and(|provider| provider.model_catalog_url.is_none())
            {
                bundled_model(model).and_then(|metadata| {
                    metadata
                        .usable_context_window_with_override(configured_window(config, metadata))
                })
            } else {
                None
            };
            context_window_text(tokens)
        }
        Some(SubagentModelRoute::Provider(_) | SubagentModelRoute::BaseProvider(_)) => {
            context_window_text(active_window)
        }
        None => "Context: unknown.".to_string(),
    }
}

fn context_window_text(tokens: Option<i64>) -> String {
    tokens.filter(|tokens| *tokens > 0).map_or_else(
        || "Context: unknown.".to_string(),
        |tokens| format!("Context: {tokens}."),
    )
}
