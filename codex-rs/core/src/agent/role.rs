//! Applies bounded agent-role overrides to an existing session config.
//!
//! Roles may customize the child or reduce its capabilities, but never replace the parent
//! session's authority. A projected layer keeps existing layer-based consumers in sync.

pub(super) use role_overrides::build_config_layer_stack as build_role_layer_stack;

use crate::config::AgentRoleConfig;
use crate::config::Config;
use crate::config::deserialize_config_toml_with_base;
use anyhow::anyhow;
use codex_agent_roles::parse_agent_role_file_contents;
use codex_config::SkillsConfig;
use codex_config::config_toml::AgentRoleForkTurns;
use codex_config::loader::resolve_relative_paths_in_config_toml;
use codex_exec_server::read_sensitive_file_to_string;
use codex_features::Feature;
use codex_features::feature_for_key;
use codex_protocol::config_types::Personality;
use codex_protocol::config_types::ReasoningSummary;
use codex_protocol::config_types::ServiceTier;
use codex_protocol::config_types::Verbosity;
use codex_protocol::config_types::WebSearchMode;
use codex_protocol::models::BaseInstructionsProvenance;
use codex_protocol::openai_models::ReasoningEffort;
use serde::Serialize;
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::LazyLock;
use toml::Value as TomlValue;

/// The role name used when a caller omits `agent_type`.
pub const DEFAULT_ROLE_NAME: &str = "default";
const AGENT_TYPE_UNAVAILABLE_ERROR: &str = "agent type is currently not available";

#[derive(Default, Serialize)]
struct AgentRoleOverrides {
    developer_instructions: Option<String>,
    model: Option<String>,
    model_context_window: Option<i64>,
    model_reasoning_effort: Option<ReasoningEffort>,
    model_reasoning_summary: Option<ReasoningSummary>,
    model_verbosity: Option<Verbosity>,
    personality: Option<Personality>,
    service_tier: Option<String>,
    web_search: Option<WebSearchMode>,
    system1: Option<System1RoleOverride>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    features: BTreeMap<String, bool>,
    skills: Option<SkillsConfig>,
    subagent_tools: Option<SubagentToolsRoleOverride>,
}

/// Projects a role's collaboration restriction into the child's `[subagent_tools]` layer.
#[derive(Serialize)]
struct SubagentToolsRoleOverride {
    collaboration: bool,
}

#[derive(Serialize)]
struct System1RoleOverride {
    enabled: Option<bool>,
    min_effort: Option<ReasoningEffort>,
    max_effort: Option<ReasoningEffort>,
    rubric_instructions: Option<String>,
}

#[derive(Debug, Default)]
pub(crate) struct AppliedRole {
    pub(crate) selected_model: bool,
    pub(crate) reasoning_effort: Option<ReasoningEffort>,
}

/// Apply role overrides without changing the configured provider default.
pub(crate) async fn apply_role_to_config(
    config: &mut Config,
    role_name: Option<&str>,
) -> Result<AppliedRole, String> {
    config.has_role_base_instructions = false;
    config.role_developer_instructions = None;
    let role_name = role_name.unwrap_or(DEFAULT_ROLE_NAME);

    let role = resolve_role_config(config, role_name)
        .cloned()
        .ok_or_else(|| format!("unknown agent_type '{role_name}'"))?;

    apply_role_to_config_inner(config, role_name, &role)
        .await
        .map_err(|err| {
            tracing::warn!("failed to apply role to config: {err}");
            AGENT_TYPE_UNAVAILABLE_ERROR.to_string()
        })
}

async fn apply_role_to_config_inner(
    config: &mut Config,
    role_name: &str,
    role: &AgentRoleConfig,
) -> anyhow::Result<AppliedRole> {
    let is_built_in = !config.agent_roles.contains_key(role_name);
    let Some(config_file) = role.config_file.as_ref() else {
        return Ok(AppliedRole::default());
    };
    let (role_layer_toml, base_instructions, collaboration) =
        load_role_layer_toml(config, config_file, is_built_in, role_name).await?;
    let system1 = role_layer_toml
        .get("system1")
        .or_else(|| role_layer_toml.get("adaptive_reasoning"));
    let has_min = system1.is_some_and(|table| table.get("min_effort").is_some());
    let has_max = system1.is_some_and(|table| table.get("max_effort").is_some());
    let disables_system1 = system1
        .and_then(|table| table.get("enabled"))
        .and_then(TomlValue::as_bool)
        == Some(false);
    let role_config = deserialize_config_toml_with_base(role_layer_toml, &config.codex_home)?;
    let system1_override = role_config
        .system1
        .as_ref()
        .filter(|settings| {
            disables_system1 || has_min || has_max || settings.rubric_instructions.is_some()
        })
        .map(|settings| System1RoleOverride {
            enabled: disables_system1.then_some(false),
            min_effort: has_min.then(|| settings.min_effort.clone()),
            max_effort: has_max.then(|| settings.max_effort.clone()),
            rubric_instructions: settings.rubric_instructions.clone(),
        });
    let mut overrides = AgentRoleOverrides {
        developer_instructions: role_config.developer_instructions,
        model: role_config.model,
        model_context_window: role_config.model_context_window,
        model_reasoning_effort: role_config.model_reasoning_effort,
        model_reasoning_summary: role_config.model_reasoning_summary,
        model_verbosity: role_config.model_verbosity,
        personality: role_config.personality,
        service_tier: role_config.service_tier,
        web_search: role_config
            .web_search
            .filter(|mode| *mode == WebSearchMode::Disabled),
        system1: system1_override,
        subagent_tools: (collaboration == Some(false)).then_some(SubagentToolsRoleOverride {
            collaboration: false,
        }),
        ..Default::default()
    };

    anyhow::ensure!(
        overrides
            .model_context_window
            .is_none_or(|window| window > 0),
        "model_context_window must be positive"
    );

    if let Some(features) = role_config.features {
        for (key, enabled) in features.entries() {
            if !enabled
                && let Some(
                    feature @ (Feature::ShellTool
                    | Feature::Apps
                    | Feature::Plugins
                    | Feature::MemoryTool
                    | Feature::RequestPermissionsTool),
                ) = feature_for_key(&key)
            {
                overrides.features.insert(feature.key().to_string(), false);
            }
        }
    }
    if let Some(mut skills) = role_config.skills {
        skills.config.retain(|skill| !skill.enabled);
        skills.bundled = skills.bundled.filter(|bundled| !bundled.enabled);
        skills.include_instructions = skills.include_instructions.filter(|enabled| !enabled);
        skills.max_context_tokens = None;
        skills.catalog_layout = None;
        if !skills.config.is_empty()
            || skills.bundled.is_some()
            || skills.include_instructions.is_some()
        {
            overrides.skills = Some(skills);
        }
    }

    let role_layer_toml = TomlValue::try_from(&overrides)?;
    if !role_layer_toml
        .as_table()
        .is_some_and(toml::map::Map::is_empty)
    {
        *config = role_overrides::build_next_config(config, role_layer_toml, &overrides)?;
    }
    if let Some(base_instructions) = base_instructions {
        config.base_instructions = Some(base_instructions);
        config.base_instructions_provenance = Some(BaseInstructionsProvenance::Custom);
        config.has_role_base_instructions = true;
    }
    Ok(AppliedRole {
        selected_model: overrides.model.is_some(),
        reasoning_effort: overrides.model_reasoning_effort,
    })
}

async fn load_role_layer_toml(
    config: &Config,
    config_file: &Path,
    is_built_in: bool,
    role_name: &str,
) -> anyhow::Result<(TomlValue, Option<String>, Option<bool>)> {
    let (role_config_toml, role_config_base, base_instructions, collaboration) = if is_built_in {
        let role_config_contents = built_in::config_file_contents(config_file)
            .map(str::to_owned)
            .ok_or(anyhow!("No corresponding config content"))?;
        let role_config_toml: TomlValue = toml::from_str(&role_config_contents)?;
        (role_config_toml, config.codex_home.as_path(), None, None)
    } else {
        let role_config_contents = read_sensitive_file_to_string(config_file).await?;
        let role_config_base = config_file
            .parent()
            .ok_or(anyhow!("No corresponding config content"))?;
        let parsed = parse_agent_role_file_contents(
            &role_config_contents,
            config_file,
            role_config_base,
            Some(role_name),
        )?;
        (
            parsed.config,
            role_config_base,
            parsed.base_instructions,
            parsed.collaboration,
        )
    };

    deserialize_config_toml_with_base(role_config_toml.clone(), role_config_base)?;
    Ok((
        resolve_relative_paths_in_config_toml(role_config_toml, role_config_base)?,
        base_instructions,
        collaboration,
    ))
}

pub(crate) fn resolve_role_config<'a>(
    config: &'a Config,
    role_name: &str,
) -> Option<&'a AgentRoleConfig> {
    config
        .agent_roles
        .get(role_name)
        .or_else(|| built_in::configs().get(role_name))
}

mod role_overrides {
    use super::*;

    pub(super) fn build_next_config(
        config: &Config,
        role_layer_toml: TomlValue,
        overrides: &AgentRoleOverrides,
    ) -> anyhow::Result<Config> {
        let mut next_config = config.clone();
        next_config.config_layer_stack = next_config
            .config_layer_stack
            .with_session_config(role_layer_toml)?;
        if let Some(model) = &overrides.model {
            next_config.model = Some(model.clone());
        }
        if let Some(window) = overrides.model_context_window {
            next_config.role_model_context_window = Some(window);
        }
        next_config.role_developer_instructions = overrides.developer_instructions.clone();
        if let Some(instructions) = &overrides.developer_instructions {
            next_config.developer_instructions = Some(instructions.clone());
        }
        if let Some(effort) = overrides.model_reasoning_effort.clone() {
            next_config.model_reasoning_effort = Some(effort);
        }
        if let Some(summary) = overrides.model_reasoning_summary {
            next_config.model_reasoning_summary = Some(summary);
        }
        if let Some(verbosity) = overrides.model_verbosity {
            next_config.model_verbosity = Some(verbosity);
        }
        if let Some(personality) = overrides.personality {
            next_config.personality = Some(personality);
        }
        if let Some(service_tier) = &overrides.service_tier {
            next_config.service_tier = match ServiceTier::from_request_value(service_tier) {
                Some(ServiceTier::Fast) => next_config
                    .features
                    .enabled(Feature::FastMode)
                    .then(|| ServiceTier::Fast.request_value().to_string()),
                Some(ServiceTier::Flex) => Some(ServiceTier::Flex.request_value().to_string()),
                None if service_tier == "ultrafast" => next_config
                    .features
                    .enabled(Feature::UltrafastMode)
                    .then(|| service_tier.clone()),
                None => Some(service_tier.clone()),
            };
        }
        if let Some(mode) = overrides.web_search {
            next_config.web_search_mode.set(mode)?;
        }
        if let Some(system1) = &overrides.system1 {
            if system1.enabled == Some(false) {
                next_config.system1.enabled = false;
                next_config.role_system1_disabled = true;
            }
            if system1.min_effort.is_some() || system1.max_effort.is_some() {
                let saved_bound = |bound: &Option<ReasoningEffort>, base: &ReasoningEffort| {
                    bound.as_ref().map(|_| base.clone())
                };
                next_config.role_system1_base_bounds.get_or_insert_with(|| {
                    (
                        saved_bound(&system1.min_effort, &config.system1.min_effort),
                        saved_bound(&system1.max_effort, &config.system1.max_effort),
                    )
                });
                if let Some(min) = &system1.min_effort {
                    next_config.system1.min_effort = min.clone();
                }
                if let Some(max) = &system1.max_effort {
                    next_config.system1.max_effort = max.clone();
                }
            }
            if let Some(rubric) = &system1.rubric_instructions {
                next_config
                    .role_system1_base_rubric
                    .get_or_insert_with(|| config.system1.rubric_instructions.clone());
                next_config.system1.rubric_instructions = Some(rubric.clone());
            }
            next_config
                .system1
                .validate_with_model_defaults((
                    &config.system1.min_effort,
                    &config.system1.max_effort,
                ))
                .map_err(|err| anyhow!(err))?;
            if system1.rubric_instructions.is_some() {
                // A managed layer can win even after the role's rubric passes validation.
                let effective = next_config.config_layer_stack.effective_config();
                let rubric = effective
                    .get("system1")
                    .and_then(|settings| settings.get("rubric_instructions"))
                    .and_then(TomlValue::as_str)
                    .ok_or_else(|| {
                        anyhow!("missing effective System1 rubric after role override")
                    })?;
                next_config.system1.rubric_instructions = Some(rubric.to_owned());
            }
        }
        if overrides.subagent_tools.is_some() {
            next_config.subagent_tools.collaboration = false;
        }
        for key in overrides.features.keys() {
            if let Some(feature) = feature_for_key(key) {
                next_config.features.disable(feature)?;
            }
        }
        if overrides
            .skills
            .as_ref()
            .is_some_and(|skills| skills.include_instructions == Some(false))
        {
            next_config.include_skill_instructions = false;
        }
        let strips_baked_personality =
            |config: &Config| config.personality == Some(Personality::None);
        if strips_baked_personality(config) != strips_baked_personality(&next_config)
            && matches!(
                config.base_instructions_provenance,
                Some(BaseInstructionsProvenance::Model { .. })
            )
        {
            next_config.base_instructions = None;
            next_config.base_instructions_provenance = None;
        }
        Ok(next_config)
    }

    pub(crate) fn build_config_layer_stack(
        config: &Config,
        role_layer_toml: &TomlValue,
    ) -> anyhow::Result<codex_config::ConfigLayerStack> {
        Ok(config
            .config_layer_stack
            .clone()
            .with_session_config(role_layer_toml.clone())?)
    }
}

pub(crate) mod spawn_tool_spec {
    use super::*;

    /// Builds the spawn-agent tool description text from built-in and configured roles.
    pub(crate) fn build(user_defined_agent_roles: &BTreeMap<String, AgentRoleConfig>) -> String {
        let built_in_roles = built_in::configs();
        build_from_configs(built_in_roles, user_defined_agent_roles)
    }

    // This function is not inlined for testing purpose.
    fn build_from_configs(
        built_in_roles: &BTreeMap<String, AgentRoleConfig>,
        user_defined_roles: &BTreeMap<String, AgentRoleConfig>,
    ) -> String {
        let mut seen = BTreeSet::new();
        let mut formatted_roles = Vec::new();
        for (name, declaration) in user_defined_roles {
            if seen.insert(name.as_str()) {
                formatted_roles.push(format_role(name, declaration));
            }
        }
        for (name, declaration) in built_in_roles {
            if seen.insert(name.as_str()) {
                formatted_roles.push(format_role(name, declaration));
            }
        }

        format!("Available roles:\n{}", formatted_roles.join("\n"))
    }

    fn format_role(name: &str, declaration: &AgentRoleConfig) -> String {
        if let Some(description) = &declaration.description {
            let role_settings_note = declaration
                .config_file
                .as_ref()
                .and_then(|config_file| {
                    built_in::config_file_contents(config_file)
                        .map(str::to_owned)
                        .or_else(|| std::fs::read_to_string(config_file).ok())
                })
                .and_then(|contents| toml::from_str::<TomlValue>(&contents).ok())
                .map(|role_toml| {
                    let model = role_toml
                        .get("model")
                        .and_then(TomlValue::as_str);
                    let reasoning_effort = role_toml
                        .get("model_reasoning_effort")
                        .and_then(TomlValue::as_str);
                    match (model, reasoning_effort) {
                        (Some(model), Some(reasoning_effort)) => format!(
                            "\n- This role defaults to model `{model}`; an explicit spawn model overrides it. Its reasoning effort is fixed at `{reasoning_effort}`."
                        ),
                        (Some(model), None) => {
                            format!(
                                "\n- This role defaults to model `{model}`; an explicit spawn model overrides it."
                            )
                        }
                        (None, Some(reasoning_effort)) => {
                            format!(
                                "\n- This role's reasoning effort is set to `{reasoning_effort}` and cannot be changed."
                            )
                        }
                        (None, None) => String::new(),
                    }
                })
                .unwrap_or_default();
            let fork_note = match declaration.fork_turns {
                Some(AgentRoleForkTurns::None) => {
                    "\n- This role skips the parent transcript even when you request `all`. Include a self-contained task and any necessary references in `message`."
                }
                None => "",
            };
            format!("{name}: {{\n{description}{role_settings_note}{fork_note}\n}}")
        } else {
            format!("{name}: no description")
        }
    }
}

mod built_in {
    use super::*;

    /// Returns the cached built-in role declarations defined in this module.
    pub(super) fn configs() -> &'static BTreeMap<String, AgentRoleConfig> {
        static CONFIG: LazyLock<BTreeMap<String, AgentRoleConfig>> = LazyLock::new(|| {
            BTreeMap::from([
                (
                    DEFAULT_ROLE_NAME.to_string(),
                    AgentRoleConfig {
                        description: Some("Default agent.".to_string()),
                        config_file: None,
                        nickname_candidates: None,
                        fork_turns: None,
                    },
                ),
                (
                    "worker".to_string(),
                    AgentRoleConfig {
                        description: Some(
                            r#"Use `worker` to answer codebase questions, diagnose issues, implement features, fix bugs, improve tests, and refactor.

Rules:
- Give workers a clear, bounded objective and expected outcome. Let them decide how to carry it out. If you only want findings, say “report findings; don’t edit files.”
- Prefer cohesive, end-to-end assignments over splitting investigation from implementation. Reuse workers for related tasks when their existing context helps.
- Trust worker findings unless conflicting evidence or material uncertainty warrants verification. Don’t repeat work without a reason.
- Parallelize independent tasks when useful, and continue unblocked work while waiting.
- For implementation, assign explicit file or module ownership and preserve concurrent edits. Give each shared prerequisite one owner, and resolve ownership overlaps before editing the affected files."#
                                .to_string(),
                        ),
                        config_file: None,
                        nickname_candidates: None,
                        fork_turns: None,
                    },
                ),
                // Awaiter is temp removed
                //                 (
                //                     "awaiter".to_string(),
                //                     AgentRoleConfig {
                //                         description: Some(r#"Use an `awaiter` agent EVERY TIME you must run a command that will take some very long time.
                // This includes, but not only:
                // * testing
                // * monitoring of a long running process
                // * explicit ask to wait for something
                //
                // Rules:
                // - When an awaiter is running, you can work on something else. If you need to wait for its completion, use the largest possible timeout.
                // - Be patient with the `awaiter`.
                // - Do not use an awaiter for every compilation/test if it won't take time. Only use if for long running commands.
                // - Close the awaiter when you're done with it."#.to_string()),
                //                         config_file: Some("awaiter.toml".to_string().parse().unwrap_or_default()),
                //                     }
                //                 )
            ])
        });
        &CONFIG
    }

    /// Resolves a built-in role `config_file` path to embedded content.
    pub(super) fn config_file_contents(path: &Path) -> Option<&'static str> {
        const AWAITER: &str = include_str!("../../assets/agent/builtins/awaiter.toml");
        match path.to_str()? {
            "awaiter.toml" => Some(AWAITER),
            _ => None,
        }
    }
}

#[cfg(test)]
#[path = "role_tests.rs"]
mod tests;
