//! Cache models by provider within one backend and account. Collaboration modes are shared.

use crate::backend_id::BackendId;
use codex_model_provider_info::ModelProviderInfo;
use codex_model_provider_info::uses_builtin_auth;
use codex_models_manager::ExternalModels;
use codex_protocol::config_types::CollaborationModeMask;
use codex_protocol::openai_models::ModelPreset;
use codex_protocol::openai_models::NativeRuntime;
use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::Arc;
use tokio::sync::Mutex;

/// Held during the config RPC. A confirmed or possible switch makes this backend's untagged model list
/// unsafe to apply for the rest of this TUI session, including after reconnecting.
pub(crate) type ProviderWrite = Arc<Mutex<bool>>;

// A custom gateway's label is cosmetic unless it selects built-in authentication.
fn is_display_rename(before: &str, after: &str) -> bool {
    !uses_builtin_auth(before) && !uses_builtin_auth(after)
}

pub(crate) fn same_catalog_source(before: &ModelProviderInfo, after: &ModelProviderInfo) -> bool {
    if before.name == after.name {
        return before == after;
    }
    is_display_rename(&before.name, &after.name)
        && *before
            == ModelProviderInfo {
                name: before.name.clone(),
                ..after.clone()
            }
}

pub(crate) const LUNA_RESERVE_MODEL: &str = "gpt-reserve";
pub(crate) const LUNA_MODEL: &str = "gpt-6-luna";

/// Check the destination provider’s models before migrating a fresh chat.
pub(crate) fn migrate_goals_for_new_chat(
    models: &[ModelPreset],
    model: Option<&str>,
    provider: &str,
    external_models: &ExternalModels,
) -> bool {
    // A model requiring another provider or native session cannot enable Persistent here.
    let provider_matches = |id: &str| {
        external_models
            .provider_for_model(id)
            .is_none_or(|route| route == provider)
    };
    model != Some(LUNA_RESERVE_MODEL)
        && model.is_none_or(provider_matches)
        && models.iter().any(|candidate| {
            supports_persistent(candidate)
                && provider_matches(&candidate.model)
                && !NativeRuntime::model_change_requires_new_thread(
                    model.unwrap_or_default(),
                    &candidate.model,
                )
        })
}

pub(crate) fn supports_persistent(model: &ModelPreset) -> bool {
    model.show_in_picker
        && model.model != LUNA_RESERVE_MODEL
        && model.supported_reasoning_efforts.iter().any(|option| {
            option.effort == codex_protocol::openai_models::ReasoningEffort::Persistent
        })
}

pub(crate) fn model_display_name(model: &str) -> &str {
    if model.eq_ignore_ascii_case(LUNA_RESERVE_MODEL) {
        "Luna Reserve"
    } else {
        model
    }
}

/// Format the GPT name like desktop, leaving provider suffixes such as (US cross-region) intact.
pub(crate) fn format_model_display_name(model: &str) -> String {
    let model = model_display_name(model);
    let (name, suffix) = model.split_at(model.find(char::is_whitespace).unwrap_or(model.len()));
    let Some((prefix, remainder)) = name.split_once('-') else {
        return model.to_string();
    };
    if !prefix.eq_ignore_ascii_case("gpt") || remainder.is_empty() {
        return model.to_string();
    }

    let mut segments = remainder.split('-');
    let first = segments.next().unwrap_or_default();
    let mut display_name = format!("GPT-{first}");
    let numeric_model = first
        .chars()
        .next()
        .is_some_and(|character| character.is_ascii_digit());
    for segment in segments {
        display_name.push(if numeric_model { ' ' } else { '-' });
        if segment.eq_ignore_ascii_case("oai") {
            display_name.push_str("OAI");
            continue;
        }

        let mut characters = segment.chars();
        if let Some(first_character) = characters.next() {
            display_name.extend(first_character.to_uppercase());
            display_name.push_str(characters.as_str());
        }
    }

    display_name.push_str(suffix);
    display_name
}

#[derive(Debug, Clone)]
pub(crate) struct ModelCatalog {
    pub(crate) backend: Option<BackendId>,
    pub(crate) provider_write: ProviderWrite,
    pub(crate) picker_generation: uuid::Uuid,
    // None keeps Cloud and unsupported or unidentified server catalogs unscoped.
    provider: Option<String>,
    default_provider: Option<String>,
    // Temporary choices for the active provider while its routing refresh is pending.
    pub(crate) retained_for_routing: bool,
    models_by_provider: HashMap<Option<String>, Arc<[ModelPreset]>>,
    pub(crate) external_models: Arc<ExternalModels>,
    pub(crate) collaboration_modes: Vec<CollaborationModeMask>,
}

impl ModelCatalog {
    pub(crate) fn new(models: Vec<ModelPreset>, provider: Option<String>) -> Self {
        Self {
            picker_generation: uuid::Uuid::new_v4(),
            default_provider: provider.clone(),
            retained_for_routing: false,
            models_by_provider: HashMap::from([(provider.clone(), models.into())]),
            provider,
            backend: None,
            provider_write: ProviderWrite::default(),
            external_models: Arc::default(),
            collaboration_modes: Vec::new(),
        }
    }

    pub(crate) fn models(&self) -> &[ModelPreset] {
        self.models_for(&self.provider)
    }

    pub(crate) fn models_mut(&mut self) -> &mut [ModelPreset] {
        self.models_by_provider
            .get_mut(&self.provider)
            .map(Arc::make_mut)
            .unwrap_or_default()
    }

    pub(crate) fn set_models(&mut self, models: Vec<ModelPreset>) {
        self.retained_for_routing = false;
        self.models_by_provider
            .insert(self.provider.clone(), models.into());
    }

    pub(crate) fn provider(&self) -> Option<&str> {
        self.provider.as_deref()
    }

    pub(crate) fn select_provider(&mut self, provider: String) {
        if self.retained_for_routing && self.provider() != Some(provider.as_str()) {
            self.models_by_provider.remove(&self.provider);
            self.retained_for_routing = false;
        }
        self.provider = Some(provider);
    }

    pub(crate) fn is_default_provider(&self) -> bool {
        self.provider == self.default_provider
    }

    pub(crate) fn default_provider(&self) -> Option<&str> {
        self.default_provider.as_deref()
    }

    /// Caches a list that only offers other destinations, without selecting its provider.
    pub(crate) fn set_models_for(&mut self, provider: Option<String>, models: Vec<ModelPreset>) {
        self.models_by_provider.insert(provider, models.into());
    }

    pub(crate) fn models_for(&self, provider: &Option<String>) -> &[ModelPreset] {
        self.models_by_provider
            .get(provider)
            .map(AsRef::as_ref)
            .unwrap_or_default()
    }

    pub(crate) fn invalidate_provider(&mut self, provider: &str) {
        // An unscoped result may include this provider, even in a bound chat.
        self.models_by_provider
            .retain(|id, _| id.as_deref().is_some_and(|id| id != provider));
        if self.models().is_empty() {
            self.retained_for_routing = false;
        }
    }

    pub(crate) fn clear_models(&mut self, except_provider: Option<&str>) {
        self.models_by_provider.retain(|provider, _| {
            except_provider.is_some() && provider.as_deref() == except_provider
        });
        self.retained_for_routing = !self.models().is_empty();
    }

    pub(crate) fn for_backend(
        mut self,
        backend: BackendId,
        writes: &mut HashMap<BackendId, ProviderWrite>,
    ) -> Self {
        self.backend = Some(backend);
        self.provider_write = writes.entry(backend).or_default().clone();
        self
    }

    pub(crate) fn provider_may_have_changed(&self) -> bool {
        self.provider_write
            .try_lock()
            .map_or(true, |changed| *changed)
    }

    pub(crate) fn with_collaboration_modes(mut self, modes: Vec<CollaborationModeMask>) -> Self {
        self.collaboration_modes = modes;
        self
    }

    pub(crate) fn with_external_models(mut self, external_models: Arc<ExternalModels>) -> Self {
        self.external_models = external_models;
        self
    }

    pub(crate) fn try_list_models(&self) -> Result<Vec<ModelPreset>, Infallible> {
        Ok(self.models().to_vec())
    }

    pub(crate) fn display_name<'a>(&'a self, model: &'a str) -> &'a str {
        self.models()
            .iter()
            .find(|preset| preset.model == model)
            .map(|preset| preset.display_name.as_str())
            .unwrap_or_else(|| model_display_name(model))
    }
}
