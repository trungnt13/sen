use crate::ConstraintError;
use crate::ConstraintResult;
use crate::FeatureRequirementsToml;
use crate::RequirementSource;
use crate::Sourced;
use crate::config_toml::ConfigToml;
use codex_features::Feature;
use codex_features::FeatureConfigSource;
use codex_features::FeatureOverrides;
use codex_features::FeatureToml;
use codex_features::Features;
use codex_features::RuntimeAuthMode;
use codex_features::canonical_feature_for_key;
use codex_features::feature_for_key;
use std::collections::BTreeMap;

pub(crate) fn configured_features(config: &ConfigToml) -> Features {
    Features::from_sources(
        FeatureConfigSource {
            features: config.features.as_ref(),
            experimental_use_unified_exec_tool: config.experimental_use_unified_exec_tool,
        },
        FeatureConfigSource::default(),
        FeatureOverrides::default(),
    )
}

pub fn resolve_startup_features(
    config: &ConfigToml,
    requirements: Option<&Sourced<FeatureRequirementsToml>>,
) -> std::io::Result<Features> {
    let mut features = configured_features(config);
    if let Some(Sourced { value, source }) = requirements {
        let pins =
            parse_feature_requirements(value.clone(), source, /*startup_warnings*/ None);
        features = normalize_candidate(features, &pins);
        validate_pinned_features(&features, &pins, Some(source))?;
    } else {
        features = normalize_candidate(features, &BTreeMap::new());
    }
    Ok(features)
}

pub fn normalize_candidate(
    mut candidate: Features,
    pinned_features: &BTreeMap<Feature, bool>,
) -> Features {
    // Legacy user opt-outs selected the removed shell backend. Only managed
    // requirements may disable the remaining unified-exec implementation.
    if !pinned_features.contains_key(&Feature::UnifiedExec) {
        candidate.enable(Feature::UnifiedExec);
    }

    for (feature, enabled) in pinned_features {
        candidate.set_enabled(*feature, *enabled);
    }
    candidate.normalize_dependencies();
    candidate
}

pub fn validate_pinned_features_constraint(
    normalized_features: &Features,
    pinned_features: &BTreeMap<Feature, bool>,
    source: Option<&RequirementSource>,
) -> ConstraintResult<()> {
    let Some(source) = source else {
        return Ok(());
    };
    let allowed = feature_requirements_display(pinned_features);
    for (feature, enabled) in pinned_features {
        if normalized_features.enabled(*feature) != *enabled {
            return Err(ConstraintError::InvalidValue {
                field_name: "features",
                candidate: format!(
                    "{}={}",
                    feature.key(),
                    normalized_features.enabled(*feature)
                ),
                allowed,
                requirement_source: source.clone(),
            });
        }
    }

    Ok(())
}

pub fn validate_pinned_features(
    normalized_features: &Features,
    pinned_features: &BTreeMap<Feature, bool>,
    source: Option<&RequirementSource>,
) -> std::io::Result<()> {
    validate_pinned_features_constraint(normalized_features, pinned_features, source)
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))
}

fn feature_requirements_display(feature_requirements: &BTreeMap<Feature, bool>) -> String {
    let values = feature_requirements
        .iter()
        .map(|(feature, enabled)| format!("{}={enabled}", feature.key()))
        .collect::<Vec<_>>();
    format!("[{}]", values.join(", "))
}

pub fn parse_feature_requirements(
    feature_requirements: FeatureRequirementsToml,
    source: &RequirementSource,
    mut startup_warnings: Option<&mut Vec<String>>,
) -> BTreeMap<Feature, bool> {
    let mut pinned_features = BTreeMap::new();
    for (key, enabled) in feature_requirements.entries {
        if key == Feature::Personality.key() || key == Feature::PluginDiscoveryPrefetch.key() {
            continue;
        }
        if key == Feature::Worktrees.key()
            || key == Feature::DeferEnvironmentContext.key()
            || key == Feature::RealtimeConversation.key()
        {
            push_feature_requirement_warning(
                &mut startup_warnings,
                format!(
                    "Ignoring removed `features` requirement `{key}` from {source}; availability no longer depends on this feature flag."
                ),
            );
            continue;
        }
        if matches!(key.as_str(), "shell_zsh_fork" | "unified_exec_zsh_fork") {
            push_feature_requirement_warning(
                &mut startup_warnings,
                format!(
                    "Ignoring removed `features` requirement `{key}` from {source}; the patched zsh backend has been removed."
                ),
            );
            continue;
        }
        if key == Feature::GuardianThreadContext.key() {
            push_feature_requirement_warning(
                &mut startup_warnings,
                format!(
                    "Ignoring removed `features` requirement `{key}` from {source}; thread-owned Guardian context is always enabled."
                ),
            );
            continue;
        }
        if key == "auto_review" {
            pinned_features.insert(Feature::GuardianApproval, enabled);
            continue;
        }

        if let Some(feature) = canonical_feature_for_key(&key) {
            pinned_features.insert(feature, enabled);
            continue;
        }

        if let Some(feature) = feature_for_key(&key) {
            push_feature_requirement_warning(
                &mut startup_warnings,
                format!(
                    "Using legacy `features` requirement `{key}` from {source}; prefer canonical feature key `{}`",
                    feature.key()
                ),
            );
            pinned_features.insert(feature, enabled);
            continue;
        }

        push_feature_requirement_warning(
            &mut startup_warnings,
            format!("Ignoring unknown `features` requirement `{key}` from {source}"),
        );
    }

    pinned_features
}

fn push_feature_requirement_warning(
    startup_warnings: &mut Option<&mut Vec<String>>,
    message: String,
) {
    tracing::warn!("{message}");
    if let Some(startup_warnings) = startup_warnings.as_deref_mut() {
        startup_warnings.push(message);
    }
}

fn explicit_feature_settings_in_config(cfg: &ConfigToml) -> Vec<(String, Feature, bool)> {
    let mut explicit_settings = Vec::new();

    if let Some(features) = cfg.features.as_ref() {
        for (key, enabled) in features.entries() {
            if let Some(feature) = feature_for_key(&key) {
                explicit_settings.push((format!("features.{key}"), feature, enabled));
            }
        }
    }
    if let Some(enabled) = cfg.experimental_use_unified_exec_tool {
        explicit_settings.push((
            "experimental_use_unified_exec_tool".to_string(),
            Feature::UnifiedExec,
            enabled,
        ));
    }
    explicit_settings
}

pub fn resolve_runtime_auth_mode(
    cfg: &ConfigToml,
    requirements: Option<&Sourced<FeatureRequirementsToml>>,
) -> std::io::Result<RuntimeAuthMode> {
    let configured = cfg
        .features
        .as_ref()
        .and_then(|features| features.runtime_agent_instances.as_ref())
        .and_then(|feature| match feature {
            FeatureToml::Enabled(_) => None,
            FeatureToml::Config(config) => config.mode,
        });
    if let Some(requirements) = requirements
        && let Some(required) = requirements.value.runtime_auth_mode
    {
        if configured.is_some_and(|mode| mode != required) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                ConstraintError::InvalidValue {
                    field_name: "features.runtime_agent_instances.mode",
                    candidate: format!("{:?}", configured.unwrap_or_default()),
                    allowed: format!("{required:?}"),
                    requirement_source: requirements.source.clone(),
                },
            ));
        }
        return Ok(required);
    }
    Ok(configured.unwrap_or_default())
}

pub fn validate_explicit_feature_settings_in_config_toml(
    cfg: &ConfigToml,
    feature_requirements: Option<&Sourced<FeatureRequirementsToml>>,
) -> std::io::Result<()> {
    resolve_runtime_auth_mode(cfg, feature_requirements)?;
    let Some(Sourced {
        value: feature_requirements,
        source,
    }) = feature_requirements
    else {
        return Ok(());
    };

    let pinned_features = parse_feature_requirements(
        feature_requirements.clone(),
        source,
        /*startup_warnings*/ None,
    );
    if pinned_features.is_empty() {
        return Ok(());
    }

    let allowed = feature_requirements_display(&pinned_features);
    for (path, feature, enabled) in explicit_feature_settings_in_config(cfg) {
        if pinned_features
            .get(&feature)
            .is_some_and(|required| *required != enabled)
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                ConstraintError::InvalidValue {
                    field_name: "features",
                    candidate: format!("{path}={enabled}"),
                    allowed,
                    requirement_source: source.clone(),
                },
            ));
        }
    }

    Ok(())
}
