//! Prepares child configuration from captured step settings and requested overrides.
//!
//! Explicit spawn models override role defaults without removing role constraints.

use crate::agent::host::AgentRuntimeServices;
use crate::agent::role::DEFAULT_ROLE_NAME;
use crate::agent::role::apply_role_to_config;
use crate::agent::role::build_role_layer_stack;
use crate::config::Config;
use crate::session::session::Session;
use crate::session::step_context::StepContext;
use crate::session::turn_context::TurnContext;
use codex_features::Feature;
use codex_models_manager::manager::RefreshStrategy;
use codex_protocol::config_types::SERVICE_TIER_DEFAULT_REQUEST_VALUE;
use codex_protocol::config_types::ServiceTier;
use codex_protocol::models::BaseInstructions;
use codex_protocol::openai_models::ModelInfo;
use codex_protocol::openai_models::ModelOrigin;
use codex_protocol::openai_models::ModelPreset;
use codex_protocol::openai_models::ReasoningEffort;
use codex_protocol::openai_models::ReasoningEffortPreset;
use codex_protocol::openai_models::ensure_reasoning_effort_supported;
use codex_protocol::openai_models::find_model;
use codex_protocol::protocol::MultiAgentVersion;
use std::sync::Arc;

pub(crate) const MAX_SPAWN_AGENT_MODEL_OVERRIDES: usize = 16;

pub(crate) fn model_supports_multi_agent_backend(
    model: &ModelPreset,
    multi_agent_version: MultiAgentVersion,
) -> bool {
    !multi_agent_version.uses_v2_runtime()
        || model.multi_agent_version != Some(MultiAgentVersion::Disabled)
}

pub(crate) struct SpawnConfigOptions<'a> {
    pub(crate) full_history_fork: bool,
    pub(crate) requested_full_history: bool,
    pub(crate) role_name: Option<&'a str>,
    pub(crate) model: Option<&'a str>,
    pub(crate) reasoning_effort: Option<ReasoningEffort>,
    pub(crate) service_tier: Option<String>,
}

pub(crate) struct PreparedSpawnConfig {
    /// The child-owned tier. The config retains the ordinary tier for descendants.
    pub(crate) service_tier: Option<String>,
    pub(crate) config: Config,
    pub(crate) model_info: Arc<ModelInfo>,
    pub(crate) role_name: Option<String>,
}

/// Resolves the final child model before validating role constraints.
#[tracing::instrument(skip_all)]
pub(crate) async fn prepare_agent_spawn_config(
    session: &Session,
    step_context: &StepContext,
    options: SpawnConfigOptions<'_>,
) -> Result<PreparedSpawnConfig, String> {
    let turn = step_context.turn.as_ref();
    let mut config =
        build_agent_spawn_config(&session.get_base_instructions().await, step_context)?;
    let has_explicit_reasoning_effort = options.reasoning_effort.is_some();
    let requested_effort = options
        .reasoning_effort
        .or_else(|| turn.config.agent_default_subagent_reasoning_effort.clone());
    let has_requested_reasoning_effort = requested_effort.is_some();
    if let Some(effort) = requested_effort {
        config.model_reasoning_effort = Some(effort);
    }
    let requested_model = options
        .model
        .or(turn.config.agent_default_subagent_model.as_deref());
    if let Some(model) = requested_model {
        config.model = Some(model.to_owned());
    }
    let mut applied_role = super::role::AppliedRole::default();
    let shares_service_tier = match &session.agent_runtime {
        AgentRuntimeServices::Controller => true,
        AgentRuntimeServices::Host(services) => services.service_tier.is_some(),
    };
    if !shares_service_tier
        && turn
            .initial_settings
            .spawn_service_tier_override()
            .is_none()
    {
        // Inherit the parent's thread preference before applying child role overrides.
        config.service_tier = session.thread_settings_snapshot().await.service_tier;
    }
    if !options.full_history_fork || options.role_name.is_some() {
        applied_role = apply_role_to_config(&mut config, options.role_name).await?;
        if options.full_history_fork && config.developer_instructions.is_none() {
            config
                .developer_instructions
                .clone_from(&turn.developer_instructions);
        }
    }
    if let Some(model) = options.model {
        config.model = Some(model.to_owned());
    }
    let selected_by_role = options.model.is_none() && applied_role.selected_model;
    if requested_model.is_some() || selected_by_role {
        config.apply_subagent_model_provider()
    } else {
        config.apply_external_model_provider()
    }
    .map_err(|err| err.to_string())?;
    if options.requested_full_history {
        config.validate_full_history_spawn(
            &step_context.settings.model_info.slug,
            &turn.config.model_provider_id,
        )?;
    }
    config
        .validate_external_subagent_model()
        .map_err(|err| err.to_string())?;
    let changed_provider = config.model_provider_id != turn.config.model_provider_id;
    let model = config
        .model
        .as_deref()
        .ok_or_else(|| "spawn_agent could not resolve the child model".to_string())?;
    if model.starts_with("agy/") {
        // Check the caller before allocating a worker. The child checks its own
        // live environment again before sending any input to print mode.
        session
            .validate_agy_turn(turn)
            .await
            .map_err(|err| err.to_string())?;
    }
    let models_manager = if changed_provider {
        session
            .services
            .local_agent_runtime
            .upgrade()
            .map_err(|err| err.to_string())?
            .models_for_child_config(&config, session)
            .await
    } else {
        Arc::clone(&session.services.models_manager)
    };
    let native_model = crate::external_runtime::is_native_model(model);
    let bound_model = config.external_models.provider_for_model(model).is_some();
    let selected_by_request = requested_model == Some(model);
    let model_before_role = requested_model.unwrap_or(&step_context.settings.model_info.slug);
    let role_changed_destination =
        selected_by_role && (model != model_before_role || changed_provider);
    let catalog_bound_model = bound_model
        && config.model_catalog.is_none()
        && config.model_provider.model_catalog_url.is_none();
    if !native_model
        && !catalog_bound_model
        && (selected_by_request || role_changed_destination && (bound_model || changed_provider))
    {
        let refresh_strategy = if changed_provider {
            RefreshStrategy::InMemory
        } else {
            RefreshStrategy::Offline
        };
        let available_models = models_manager
            .list_models(refresh_strategy, config.http_client_factory())
            .await;
        validate_spawn_agent_model(&available_models, model, turn.multi_agent_version)?;
    }
    let model_info = models_manager
        .get_model_info(model, &config.to_models_manager_config())
        .await;
    if catalog_bound_model
        && turn.multi_agent_version.uses_v2_runtime()
        && model_info.multi_agent_version == Some(MultiAgentVersion::Disabled)
    {
        return Err(format!("Model `{model}` does not support spawning."));
    }
    if !has_requested_reasoning_effort
        && applied_role.reasoning_effort.is_none()
        && (selected_by_request
            || role_changed_destination && (native_model || bound_model || changed_provider))
    {
        config.model_reasoning_effort =
            if native_model && model_info.origin == ModelOrigin::Synthetic {
                None
            } else {
                model_info.default_reasoning_level.clone()
            };
    }
    if turn.multi_agent_version.uses_v2_runtime()
        && !has_explicit_reasoning_effort
        && applied_role.reasoning_effort.is_none()
        && let Some(reasoning_effort) = config
            .model
            .as_deref()
            .and_then(|model| config.subagent_default_reasoning.get(model))
    {
        config.model_reasoning_effort = Some(reasoning_effort.clone());
    }
    if model_info.origin != ModelOrigin::Synthetic
        && let Some(effort) = config.model_reasoning_effort.as_ref()
    {
        validate_spawn_agent_reasoning_effort(
            model,
            &model_info.supported_reasoning_levels,
            effort,
        )?;
    }
    let requested_tier = options
        .service_tier
        .filter(|_| turn.config.multi_agent_v2.expose_spawn_agent_service_tier);
    let service_tier = if let Some(requested_tier) = requested_tier {
        let requested_tier = ServiceTier::from_request_value(&requested_tier)
            .map(|tier| tier.request_value().to_string())
            .unwrap_or(requested_tier);
        validate_requested_service_tier(&config, &model_info, &requested_tier)?;
        Some(requested_tier)
    } else {
        apply_spawn_agent_service_tier(session, &mut config, &model_info).await?;
        None
    };
    apply_spawn_agent_runtime_overrides(&mut config, turn)?;

    // Remember an applied configured default so cold reload reapplies its restrictions.
    let role_name = options
        .role_name
        .or_else(|| {
            (!options.full_history_fork
                && config
                    .agent_roles
                    .get(DEFAULT_ROLE_NAME)
                    .is_some_and(|role| role.config_file.is_some()))
            .then_some(DEFAULT_ROLE_NAME)
        })
        .map(str::to_owned);
    Ok(PreparedSpawnConfig {
        config,
        model_info: model_info.model,
        role_name,
        service_tier,
    })
}

/// Builds the base config snapshot for a newly spawned sub-agent.
///
/// The returned config starts from the parent's effective config and then refreshes the
/// model selection and reasoning settings captured for the invoking step, plus the turn's
/// runtime approval policy, sandbox, and cwd. Role-specific overrides are layered
/// after this step; skipping this helper and cloning stale config state directly can send the child
/// agent out with the wrong provider or runtime policy.
pub(crate) fn build_agent_spawn_config(
    base_instructions: &BaseInstructions,
    step_context: &StepContext,
) -> Result<Config, String> {
    let mut config = build_agent_shared_config(step_context.turn.as_ref())?;
    let settings = &step_context.settings;
    config.model = Some(settings.model_info.slug.clone());
    config.model_reasoning_effort = settings.effective_reasoning_effort();
    config.model_reasoning_summary = Some(settings.reasoning_summary);
    config.base_instructions = Some(base_instructions.text.clone());
    config.base_instructions_provenance = base_instructions.provenance.clone();
    Ok(config)
}

pub(crate) fn build_agent_resume_config(turn: &TurnContext) -> Result<Config, String> {
    let mut config = build_agent_shared_config(turn)?;
    // For resume, keep base instructions sourced from rollout/session metadata.
    config.base_instructions = None;
    config.base_instructions_provenance = None;
    Ok(config)
}

fn build_agent_shared_config(turn: &TurnContext) -> Result<Config, String> {
    let base_config = turn.config.clone();
    let mut config = (*base_config).clone();
    if let Some(tier) = turn.initial_settings.spawn_service_tier_override() {
        config.service_tier.clone_from(&tier.inherited_service_tier);
    }
    config.role_model_context_window = None;
    config.has_role_base_instructions = false;
    config.role_developer_instructions = None;
    if let Some(rubric) = config.role_system1_base_rubric.take() {
        config.system1.rubric_instructions = rubric;
        config.config_layer_stack = config
            .config_layer_stack
            .without_last_session_section_key("system1", "rubric_instructions");
    }
    let (min, max) = std::mem::take(&mut config.system1.role_base_bounds);
    if min.is_some() || max.is_some() {
        let min = min.unwrap_or_else(|| config.system1.min_effort.clone());
        let max = max.unwrap_or_else(|| config.system1.max_effort.clone());
        let reset = toml::Value::try_from(serde_json::json!({
            "system1": { "min_effort": min, "max_effort": max }
        }))
        .map_err(|err| err.to_string())?;
        config.config_layer_stack =
            build_role_layer_stack(&config, &reset).map_err(|err| err.to_string())?;
        config.system1.min_effort = min;
        config.system1.max_effort = max;
    }
    config.model_context_window = config.inherited_subagent_context_window();
    if config
        .features
        .enabled(Feature::SubagentDefaultContextLimits)
    {
        config.model_auto_compact_token_limit = None;
    }
    // Leave out the parent's resolved prompts. Child startup restores configured preferences.
    config.token_budget = turn.configured_token_budget.clone();
    if let Some(thread_namespaces) = &turn.overridden_direct_only_tool_namespaces {
        config
            .code_mode
            .direct_only_tool_namespaces
            .clone_from(thread_namespaces);
    }
    config.model = Some(turn.model_info().slug.clone());
    config.model_provider = turn.provider.info().clone();
    config.model_reasoning_effort = turn
        .reasoning_effort()
        .or(turn.model_info().default_reasoning_level.as_ref())
        .cloned();
    config.model_reasoning_summary = Some(turn.reasoning_summary());
    config.developer_instructions = inherited_developer_instructions(turn);
    apply_spawn_agent_runtime_overrides(&mut config, turn)?;

    Ok(config)
}

pub(crate) fn inherited_developer_instructions(turn: &TurnContext) -> Option<String> {
    if turn.multi_agent_version.uses_v2_runtime()
        && let Some(instructions) = &turn.config.multi_agent_v2.subagent_developer_instructions
    {
        return Some(instructions.clone());
    }
    turn.developer_instructions.clone()
}

/// Copies runtime-only turn state onto a child config before it is handed to `AgentControl`.
///
/// These values are chosen by the live turn rather than persisted config, so leaving them stale can
/// make a child agent disagree with its parent about approval policy, cwd, or sandboxing.
fn apply_spawn_agent_runtime_overrides(
    config: &mut Config,
    turn: &TurnContext,
) -> Result<(), String> {
    config
        .permissions
        .approval_policy
        .set(turn.approval_policy())
        .map_err(|err| format!("approval_policy is invalid: {err}"))?;
    config.approvals_reviewer = turn.config.approvals_reviewer;
    config
        .spawn_environment_ids
        .clone_from(&turn.config.spawn_environment_ids);
    #[allow(deprecated)]
    let turn_cwd = turn.cwd.clone();
    config.cwd = turn_cwd;
    config
        .permissions
        .set_permission_profile_from_session_snapshot(
            turn.config
                .permissions
                .permission_profile_state()
                .snapshot(),
        )
        .map_err(|err| format!("permission_profile is invalid: {err}"))?;
    Ok(())
}

pub(crate) fn validate_requested_service_tier(
    config: &Config,
    model: &ModelInfo,
    service_tier: &str,
) -> Result<(), String> {
    if service_tier == SERVICE_TIER_DEFAULT_REQUEST_VALUE
        || (!crate::external_runtime::is_native_model(&model.slug)
            && config.features.service_tier_enabled(service_tier)
            && model.supports_service_tier(service_tier))
    {
        return Ok(());
    }
    Err(format!(
        "Service tier `{service_tier}` is unavailable for model `{}`. Omit service_tier to inherit the usual tier.",
        model.slug
    ))
}

#[tracing::instrument(skip_all)]
pub(crate) async fn resolve_spawn_agent_model_overrides(
    session: &Session,
    step_context: &StepContext,
    config: &Config,
    requested_model: Option<&str>,
    requested_reasoning_effort: Option<ReasoningEffort>,
) -> Result<Option<(String, Option<ReasoningEffort>)>, String> {
    let turn = step_context.turn.as_ref();
    let requested_model = requested_model.or(turn.config.agent_default_subagent_model.as_deref());
    let requested_reasoning_effort = requested_reasoning_effort
        .or_else(|| turn.config.agent_default_subagent_reasoning_effort.clone());

    if let Some(requested_model) = requested_model {
        let mut config = config.clone();
        config.model = Some(requested_model.to_owned());
        config
            .apply_subagent_model_provider()
            .map_err(|error| error.to_string())?;
        config
            .validate_external_subagent_model()
            .map_err(|error| error.to_string())?;
        let changed_provider = config.model_provider_id != turn.config.model_provider_id;
        let models_manager = if changed_provider {
            session
                .services
                .local_agent_runtime
                .upgrade()
                .map_err(|error| error.to_string())?
                .models_for_child_config(&config, session)
                .await
        } else {
            Arc::clone(&session.services.models_manager)
        };
        let native_model = crate::external_runtime::is_native_model(requested_model);
        let catalog_bound_model = config
            .external_models
            .provider_for_model(requested_model)
            .is_some()
            && config.model_catalog.is_none()
            && config.model_provider.model_catalog_url.is_none();
        if !native_model && !catalog_bound_model {
            let refresh = if changed_provider {
                RefreshStrategy::InMemory
            } else {
                RefreshStrategy::Offline
            };
            let available_models = models_manager
                .list_models(refresh, config.http_client_factory())
                .await;
            validate_spawn_agent_model(
                &available_models,
                requested_model,
                turn.multi_agent_version,
            )?;
        }
        let model_info = models_manager
            .get_model_info(requested_model, &config.to_models_manager_config())
            .await;
        if catalog_bound_model
            && turn.multi_agent_version.uses_v2_runtime()
            && model_info.multi_agent_version == Some(MultiAgentVersion::Disabled)
        {
            return Err(format!(
                "Model `{requested_model}` does not support spawning."
            ));
        }
        if let Some(effort) = &requested_reasoning_effort
            && model_info.origin != ModelOrigin::Synthetic
        {
            validate_spawn_agent_reasoning_effort(
                requested_model,
                &model_info.supported_reasoning_levels,
                effort,
            )?;
        }
        let effort = requested_reasoning_effort.or_else(|| {
            if native_model && model_info.origin == ModelOrigin::Synthetic {
                None
            } else {
                model_info.default_reasoning_level.clone()
            }
        });
        return Ok(Some((requested_model.to_owned(), effort)));
    }

    if let Some(effort) = requested_reasoning_effort {
        let model = &step_context.settings.model_info;
        if model.origin != ModelOrigin::Synthetic {
            validate_spawn_agent_reasoning_effort(
                &model.slug,
                &model.supported_reasoning_levels,
                &effort,
            )?;
        }
        return Ok(Some((model.slug.clone(), Some(effort))));
    }

    Ok(None)
}

#[tracing::instrument(skip_all)]
pub(crate) async fn apply_spawn_agent_service_tier(
    session: &Session,
    config: &mut Config,
    model_info: &ModelInfo,
) -> Result<(), String> {
    if crate::external_runtime::is_native_model(&model_info.slug) {
        if matching_subagent_service_tier(
            config,
            &model_info.slug,
            config.model_reasoning_effort.as_ref(),
        )
        .is_some_and(|tier| tier != SERVICE_TIER_DEFAULT_REQUEST_VALUE)
        {
            return Err("Native runtimes do not support service tiers".to_string());
        }
        config.service_tier = None;
        return Ok(());
    }
    let effort = config
        .model_reasoning_effort
        .as_ref()
        .or(model_info.default_reasoning_level.as_ref());
    let inherited_tier = crate::agent::host::service_tier(session, config.service_tier.clone())
        .await
        .filter(|tier| {
            tier == SERVICE_TIER_DEFAULT_REQUEST_VALUE || model_info.supports_service_tier(tier)
        });
    config.service_tier = select_subagent_service_tier(config, model_info, effort, inherited_tier)?;
    Ok(())
}

/// Applies a matching child rule before the live root preference; unmatched children inherit it.
pub(crate) fn select_subagent_service_tier(
    config: &Config,
    model_info: &ModelInfo,
    reasoning_effort: Option<&ReasoningEffort>,
    inherited_service_tier: Option<String>,
) -> Result<Option<String>, String> {
    let configured_tier =
        matching_subagent_service_tier(config, &model_info.slug, reasoning_effort);
    let Some(configured_tier) = configured_tier else {
        return Ok(inherited_service_tier);
    };
    if configured_tier == SERVICE_TIER_DEFAULT_REQUEST_VALUE {
        return Ok(Some(configured_tier.clone()));
    }
    let normalized_tier = match ServiceTier::from_request_value(configured_tier) {
        Some(tier) => tier.request_value(),
        None => configured_tier,
    };
    if normalized_tier != ServiceTier::Flex.request_value()
        && !config.features.enabled(Feature::FastMode)
    {
        return Err(format!(
            "Subagent service tier `{configured_tier}` for model `{}` requires features.fast_mode",
            model_info.slug
        ));
    }
    if !model_info.supports_service_tier(normalized_tier) {
        return Err(format!(
            "Subagent service tier `{configured_tier}` is not supported for model `{}`",
            model_info.slug
        ));
    }
    Ok(Some(normalized_tier.to_string()))
}

pub(crate) fn matching_subagent_service_tier<'a>(
    config: &'a Config,
    model: &str,
    reasoning_effort: Option<&ReasoningEffort>,
) -> Option<&'a String> {
    reasoning_effort.and_then(|effort| config.subagent_service_tiers.get(model)?.get(effort))
}

fn validate_spawn_agent_model(
    available_models: &[ModelPreset],
    requested_model: &str,
    multi_agent_version: MultiAgentVersion,
) -> Result<(), String> {
    find_model(
        available_models.iter().filter(|model| {
            model_supports_multi_agent_backend(model, multi_agent_version)
        }),
        requested_model,
        MAX_SPAWN_AGENT_MODEL_OVERRIDES,
    ).map(|_| ()).map_err(|available| {
        let available = available.join(", ");
        format!(
            "Unknown model `{requested_model}` for spawn_agent. Available models (up to {MAX_SPAWN_AGENT_MODEL_OVERRIDES} shown; list may be incomplete): {available}"
        )
    })
}

fn validate_spawn_agent_reasoning_effort(
    model: &str,
    supported_reasoning_levels: &[ReasoningEffortPreset],
    requested_reasoning_effort: &ReasoningEffort,
) -> Result<(), String> {
    ensure_reasoning_effort_supported(
        model,
        supported_reasoning_levels
            .iter()
            .map(|preset| &preset.effort),
        requested_reasoning_effort,
    )
}
