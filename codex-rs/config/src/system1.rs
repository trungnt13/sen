//! Opt-in controls for choosing ordinary reasoning budgets without changing execution modes.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use codex_protocol::openai_models::NativeRuntime;
use codex_protocol::openai_models::ReasoningEffort;
use schemars::JsonSchema;
use serde::Deserialize;
use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum System1Trigger {
    TurnStart,
    ToolResult,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum System1StepCadence {
    Fixed(#[schemars(range(min = 1))] u64),
    Adaptive(AdaptiveCadence),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AdaptiveCadence {
    Adaptive,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum System1Backend {
    Openai,
    Typesafe,
}

const JEV_MODEL: &str = "jev-1.16.0";

static BUILTIN_PROFILES: LazyLock<BTreeMap<&str, System1Profile>> = LazyLock::new(|| {
    [
        ("jev", System1Backend::Typesafe, JEV_MODEL, "JEV_API_KEY"),
        (
            "decision_api",
            System1Backend::Openai,
            "gpt-6-luna",
            "OPENAI_API_KEY",
        ),
    ]
    .into_iter()
    .map(|(name, backend, model, key)| {
        (
            name,
            System1Profile {
                include_images: false,
                backend,
                endpoint: None,
                model: model.to_string(),
                api_key_env: key.to_string(),
            },
        )
    })
    .collect()
});

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(try_from = "System1ProfileToml", deny_unknown_fields)]
pub struct System1Profile {
    /// Allow this endpoint to receive current-turn user images.
    #[serde(default)]
    pub include_images: bool,
    #[serde(rename = "protocol", alias = "backend")]
    pub backend: System1Backend,
    #[serde(default)]
    pub endpoint: Option<String>,
    /// Required for OpenAI. TypeSafe defaults to jev-1.16.0.
    #[schemars(with = "Option<String>")]
    pub model: String,
    /// Environment variable name, never the credential itself.
    pub api_key_env: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct System1ProfileToml {
    #[serde(default)]
    include_images: bool,
    #[serde(rename = "protocol", alias = "backend")]
    backend: System1Backend,
    endpoint: Option<String>,
    model: Option<String>,
    api_key_env: String,
}

impl TryFrom<System1ProfileToml> for System1Profile {
    type Error = &'static str;

    fn try_from(profile: System1ProfileToml) -> Result<Self, Self::Error> {
        let model = match (profile.model, profile.backend) {
            (Some(model), _) => model,
            (None, System1Backend::Typesafe) => JEV_MODEL.to_string(),
            (None, System1Backend::Openai) => {
                return Err("System1 OpenAI profiles require a model");
            }
        };
        Ok(Self {
            include_images: profile.include_images,
            backend: profile.backend,
            endpoint: profile.endpoint,
            model,
            api_key_env: profile.api_key_env,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct System1ModelPolicy {
    pub min_effort: Option<ReasoningEffort>,
    pub max_effort: Option<ReasoningEffort>,
    pub rubric_instructions: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct System1Config {
    pub enabled: bool,
    /// Adapt turns 1, 1 + N, 1 + 2N, ... independently in each agent.
    #[schemars(range(min = 1))]
    pub decision_every_n_turns: u64,
    /// Wait N model steps after each accepted decision in selected turns.
    /// The first eligible step is due; failures do not restart the spacing.
    /// Each new turn starts without a previous accepted decision.
    pub decision_every_n_steps: System1StepCadence,
    /// Select jev, decision_api, or a configured profile. Explicit profiles replace built-ins.
    pub profile: Option<String>,
    pub profiles: BTreeMap<String, System1Profile>,
    /// Overrides for canonical executing model IDs or families with one wildcard.
    pub models: BTreeMap<String, System1ModelPolicy>,
    /// Retain the pre-role value only on sides explicitly restricted by this role.
    #[serde(skip)]
    pub role_base_bounds: (Option<ReasoningEffort>, Option<ReasoningEffort>),
    pub min_effort: ReasoningEffort,
    pub max_effort: ReasoningEffort,
    #[schemars(range(min = 1, max = 5000))]
    pub decision_timeout_ms: u64,
    #[schemars(range(min = 128, max = 32768))]
    pub max_context_bytes: usize,
    pub update_on: Vec<System1Trigger>,
    pub low_effort_description: String,
    pub medium_effort_description: String,
    pub high_effort_description: String,
    pub xhigh_effort_description: String,
    pub max_effort_description: String,
    pub rubric_instructions: Option<String>,
}

impl Default for System1Config {
    fn default() -> Self {
        Self {
            enabled: false,
            decision_every_n_turns: 1,
            decision_every_n_steps: System1StepCadence::Adaptive(AdaptiveCadence::Adaptive),
            profile: None,
            profiles: BTreeMap::new(),
            models: BTreeMap::new(),
            role_base_bounds: (None, None),
            min_effort: ReasoningEffort::Low,
            max_effort: ReasoningEffort::Max,
            decision_timeout_ms: 200,
            max_context_bytes: 8192,
            update_on: vec![System1Trigger::TurnStart, System1Trigger::ToolResult],
            low_effort_description: "Direct execution or reporting a verified result when no judgment remains.".to_string(),
            medium_effort_description: "Settled work that still requires care. The intended outcome, approach, and verification criteria are clear.".to_string(),
            high_effort_description: "Substantive work within the model's normal capabilities. Investigate problems, interpret evidence, develop solutions, and exercise professional judgment using established knowledge and methods.".to_string(),
            xhigh_effort_description: "Difficult judgment requiring deeper reasoning to distinguish plausible explanations, reconcile interacting constraints, uncover subtle errors, or resolve consequential uncertainty that ordinary analysis may miss.".to_string(),
            max_effort_description: "Exceptional intellectual demand requiring rare expertise, original insight, reasoning beyond established approaches, or resolving deeply ambiguous and consequential trade-offs. Use when pursuing unprecedented outcomes, challenging fundamental assumptions, or making decisions whose errors could invalidate substantial subsequent work, and deeper reasoning could materially improve the outcome. Do not select solely because the task is large, technical, or important.".to_string(),
            rubric_instructions: None,
        }
    }
}

impl System1Config {
    /// Returns the choice description, or `None` for unsupported effort levels.
    pub fn effort_description(&self, effort: &ReasoningEffort) -> Option<&str> {
        match effort {
            ReasoningEffort::None => {
                Some("No reasoning budget for direct execution without deliberation.")
            }
            ReasoningEffort::Minimal => {
                Some("Minimal reasoning for trivial tasks and simple direct responses.")
            }
            ReasoningEffort::Low => Some(&self.low_effort_description),
            ReasoningEffort::Medium => Some(&self.medium_effort_description),
            ReasoningEffort::High => Some(&self.high_effort_description),
            ReasoningEffort::XHigh => Some(&self.xhigh_effort_description),
            ReasoningEffort::Max => Some(&self.max_effort_description),
            ReasoningEffort::Ultra | ReasoningEffort::Persistent | ReasoningEffort::Custom(_) => {
                None
            }
        }
    }

    pub fn selected_profile(&self) -> Result<(&str, &System1Profile), String> {
        let name = self.profile.as_deref().ok_or_else(|| {
            "System1 requires system1.profile to select jev, decision_api, or a configured profile"
                .to_string()
        })?;
        self.profiles
            .get(name)
            .or_else(|| BUILTIN_PROFILES.get(name))
            .map(|profile| (name, profile))
            .ok_or_else(|| format!("system1.profile references unknown profile {name:?}"))
    }

    /// Share effort policy across routes without changing the model used for execution.
    pub fn policy_model_id(id: &str) -> &str {
        let model = NativeRuntime::for_model(id).map_or(id, |(_, model)| model);
        // Claude Code uses opus-… while Cursor uses claude-opus-….
        model.strip_prefix("claude-").unwrap_or(model)
    }

    /// Return only explicit model limits; the caller applies role and global settings.
    pub fn model_policy(
        &self,
        id: &str,
    ) -> (
        Option<&ReasoningEffort>,
        Option<&ReasoningEffort>,
        Option<&str>,
    ) {
        if self.models.is_empty() {
            return (None, None, None);
        }
        let shared = Self::policy_model_id(id);
        // BTreeMap order breaks equal-length ties lexically. A wildcard key
        // matches itself most specifically when validating the family alone.
        let family = self
            .models
            .iter()
            .filter(|(key, _)| {
                key.split_once('*').is_some_and(|(prefix, suffix)| {
                    [id, shared].into_iter().any(|name| {
                        name.strip_prefix(prefix)
                            .is_some_and(|tail| tail.ends_with(suffix))
                    })
                })
            })
            .min_by_key(|(key, _)| std::cmp::Reverse(key.len()))
            .map(|(_, policy)| policy);
        let exact = self.models.get(id);
        let common = self.models.get(shared);
        (
            exact
                .and_then(|p| p.min_effort.as_ref())
                .or_else(|| common?.min_effort.as_ref())
                .or_else(|| family?.min_effort.as_ref()),
            exact
                .and_then(|p| p.max_effort.as_ref())
                .or_else(|| common?.max_effort.as_ref())
                .or_else(|| family?.max_effort.as_ref()),
            exact
                .and_then(|p| p.rubric_instructions.as_deref())
                .or_else(|| common?.rubric_instructions.as_deref())
                .or_else(|| family?.rubric_instructions.as_deref()),
        )
    }

    pub fn validate(&self) -> Result<(), String> {
        let zero_steps = self.decision_every_n_steps == System1StepCadence::Fixed(0);
        if self.decision_every_n_turns == 0 || zero_steps {
            return Err("system1 decision_every_n_turns and decision_every_n_steps must be positive integers".to_string());
        }
        let ordinary_efforts = [
            ReasoningEffort::None,
            ReasoningEffort::Minimal,
            ReasoningEffort::Low,
            ReasoningEffort::Medium,
            ReasoningEffort::High,
            ReasoningEffort::XHigh,
            ReasoningEffort::Max,
        ];
        let min = ordinary_efforts
            .iter()
            .position(|effort| effort == &self.min_effort);
        let max = ordinary_efforts
            .iter()
            .position(|effort| effort == &self.max_effort);
        let (Some(min), Some(max)) = (min, max) else {
            return Err("system1 effort bounds must be ordinary levels: none, minimal, low, medium, high, xhigh, max".to_string());
        };
        if min > max {
            return Err("system1.min_effort must not exceed max_effort".to_string());
        }
        for (id, policy) in &self.models {
            if id.is_empty()
                || id.matches('*').count() > 1
                || id.contains(|ch: char| ch.is_whitespace() || ch.is_control())
            {
                return Err("system1.models keys must be nonempty IDs with at most one * and no whitespace or control characters".to_string());
            }
            let rank = |effort| ordinary_efforts.iter().position(|level| level == effort);
            let (min, max, _) = self.model_policy(id);
            let (base_min, base_max) = &self.role_base_bounds;
            let min = rank(min.or(base_min.as_ref()).unwrap_or(&self.min_effort));
            let max = rank(max.or(base_max.as_ref()).unwrap_or(&self.max_effort));
            if !matches!((min, max), (Some(min), Some(max)) if min <= max) {
                return Err(format!(
                    "system1.models[{id:?}] requires an ordered range of ordinary efforts"
                ));
            }
            if policy
                .rubric_instructions
                .as_ref()
                .is_some_and(|rubric| rubric.trim().is_empty() || rubric.len() > 4096)
            {
                return Err(format!(
                    "system1.models[{id:?}].rubric_instructions must be nonblank and at most 4096 UTF-8 bytes"
                ));
            }
        }
        if self.enabled || self.profile.is_some() {
            self.selected_profile()?;
        }
        for (name, profile) in &self.profiles {
            if name.trim().is_empty() {
                return Err("system1 profile names must not be blank".to_string());
            }
            profile.validate()?;
        }
        if !(1..=5000).contains(&self.decision_timeout_ms) {
            return Err("system1.decision_timeout_ms must be between 1 and 5000".to_string());
        }
        if !(128..=32768).contains(&self.max_context_bytes) {
            return Err("system1.max_context_bytes must be between 128 and 32768".to_string());
        }
        for (name, description) in [
            ("low_effort_description", &self.low_effort_description),
            ("medium_effort_description", &self.medium_effort_description),
            ("high_effort_description", &self.high_effort_description),
            ("xhigh_effort_description", &self.xhigh_effort_description),
            ("max_effort_description", &self.max_effort_description),
        ] {
            if description.trim().is_empty() {
                return Err(format!("system1.{name} must not be blank"));
            }
            if description.len() > 4096 {
                return Err(format!("system1.{name} must not exceed 4096 UTF-8 bytes"));
            }
        }
        if let Some(rubric) = &self.rubric_instructions {
            if rubric.trim().is_empty() {
                return Err("system1.rubric_instructions must not be blank".to_string());
            }
            if rubric.len() > 4096 {
                return Err(
                    "system1.rubric_instructions must not exceed 4096 UTF-8 bytes".to_string(),
                );
            }
        }
        Ok(())
    }
}

impl System1Profile {
    fn validate(&self) -> Result<(), String> {
        if self
            .endpoint
            .as_ref()
            .is_some_and(|endpoint| endpoint.trim().is_empty())
        {
            return Err("system1 profile endpoint must not be blank".to_string());
        }
        if self.model.trim().is_empty() {
            return Err("system1 decision model must not be blank".to_string());
        }
        let mut name = self.api_key_env.bytes();
        if !name
            .next()
            .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_')
            || !name.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        {
            return Err("system1 API key environment variable must be an ASCII environment variable identifier".to_string());
        }
        Ok(())
    }
}
