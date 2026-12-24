use codex_protocol::config_types::ExternalModelRoute;
use codex_protocol::openai_models::ModelInfo;
use codex_protocol::openai_models::ReasoningEffort;
use codex_protocol::openai_models::is_native_runtime_model;
use serde::Deserialize;
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::sync::LazyLock;

#[derive(Deserialize)]
struct Catalog {
    models: Vec<Entry>,
}

#[derive(Deserialize)]
struct Entry {
    model_provider: Option<String>,
    #[serde(flatten)]
    model: ModelInfo,
}

static CATALOG: LazyLock<Catalog> = LazyLock::new(|| {
    let mut catalog: Catalog = serde_json::from_str(include_str!("../external_models.json"))
        .expect("bundled external model catalog must be valid");
    for entry in &mut catalog.models {
        if entry.model_provider.is_some() && entry.model.model_messages.is_none() {
            entry.model.model_messages = Some(codex_protocol::openai_models::ModelMessages {
                instructions_template: Some(crate::model_info::BASE_INSTRUCTIONS.into()),
                ..Default::default()
            });
        }
    }
    if let Some(neon) = catalog
        .models
        .iter()
        .find(|entry| entry.model.slug == "agy/gemini-4-neon")
    {
        catalog.models.push(Entry {
            model_provider: None,
            model: ModelInfo {
                slug: "agy/gemini-4-hydrogen".into(),
                display_name: "Gemini 4 Hydrogen · Agy".into(),
                priority: 114,
                default_reasoning_level: Some(ReasoningEffort::Medium),
                ..neon.model.clone()
            },
        });
    }
    catalog
});

static BUNDLED_ROUTES: LazyLock<BTreeMap<String, ExternalModelRoute>> = LazyLock::new(|| {
    let routes = CATALOG
        .models
        .iter()
        .map(|entry| {
            (
                entry.model.slug.clone(),
                ExternalModelRoute {
                    model_provider: entry.model_provider.clone(),
                },
            )
        })
        .collect();
    validate_routes(&routes).expect("bundled external model routes must be valid");
    routes
});

/// Provider bindings for external model IDs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExternalModels {
    routes: Cow<'static, BTreeMap<String, ExternalModelRoute>>,
}

impl Default for ExternalModels {
    fn default() -> Self {
        Self {
            routes: Cow::Borrowed(&BUNDLED_ROUTES),
        }
    }
}

const GEMINI_PROVIDER_ID: &str = "gemini";

impl ExternalModels {
    pub fn from_config(config: &BTreeMap<String, ExternalModelRoute>) -> Result<Self, String> {
        let mut models = Self::default();
        if !config.is_empty() {
            let routes = models.routes.to_mut();
            for (slug, route) in config {
                if BUNDLED_ROUTES
                    .get(slug)
                    .and_then(|bundled| bundled.model_provider.as_deref())
                    == Some(GEMINI_PROVIDER_ID)
                    && route
                        .model_provider
                        .as_deref()
                        .is_some_and(|provider| provider != GEMINI_PROVIDER_ID)
                {
                    return Err(format!(
                        "external_models.{slug}: bundled Gemini models cannot be rebound to another `model_provider`"
                    ));
                }
                let entry = routes.entry(slug.clone()).or_default();
                if let Some(provider) = &route.model_provider {
                    entry.model_provider = Some(provider.clone());
                }
            }
            validate_routes(routes)?;
        }
        Ok(models)
    }

    /// Keeps an existing chat on its saved provider after a route edit.
    pub fn retain_saved_provider(&mut self, model: &str, provider: &str) {
        if self
            .provider_for_model(model)
            .is_some_and(|bound| bound != provider)
        {
            self.routes.to_mut().insert(
                model.to_owned(),
                ExternalModelRoute {
                    model_provider: Some(provider.to_owned()),
                },
            );
        }
    }

    pub fn provider_for_model(&self, model: &str) -> Option<&str> {
        self.routes.get(model)?.model_provider.as_deref()
    }

    pub fn provider_has_model_bindings(&self, provider: &str) -> bool {
        self.routes
            .values()
            .any(|route| route.model_provider.as_deref() == Some(provider))
    }

    pub fn default_bundled_provider_model(&self, provider: &str) -> Option<&'static str> {
        models()
            .filter(|model| {
                self.provider_for_model(&model.slug) == Some(provider)
                    && model.visibility == codex_protocol::openai_models::ModelVisibility::List
            })
            .min_by_key(|model| model.priority)
            .map(|model| model.slug.as_str())
    }
}

fn validate_routes(routes: &BTreeMap<String, ExternalModelRoute>) -> Result<(), String> {
    for (slug, route) in routes {
        let slug = slug.as_str();
        let invalid = |message: &str| format!("external_models.{slug}: {message}");
        if slug.is_empty() || slug != slug.trim() {
            return Err(invalid("invalid model ID"));
        }
        match route.model_provider.as_deref() {
            Some(_) if is_native_runtime_model(slug) => {
                return Err(invalid(
                    "native runtime models cannot specify `model_provider`",
                ));
            }
            Some(provider) if provider.is_empty() || provider != provider.trim() => {
                return Err(invalid("invalid `model_provider`"));
            }
            None if !is_native_runtime_model(slug) => {
                return Err(invalid(
                    "non-native external models require `model_provider`",
                ));
            }
            Some(_) | None => {}
        }
    }
    Ok(())
}

// Bundled-only access for callers that have no configuration.
static DEFAULT_EXTERNAL_MODELS: LazyLock<ExternalModels> = LazyLock::new(ExternalModels::default);

pub fn provider_for_model(model: &str) -> Option<&'static str> {
    DEFAULT_EXTERNAL_MODELS.provider_for_model(model)
}

pub fn provider_has_model_bindings(provider: &str) -> bool {
    DEFAULT_EXTERNAL_MODELS.provider_has_model_bindings(provider)
}

pub fn bundled_model(model: &str) -> Option<&'static ModelInfo> {
    models().find(|info| info.slug == model)
}

pub(crate) fn models() -> impl Iterator<Item = &'static ModelInfo> {
    CATALOG.models.iter().map(|entry| &entry.model)
}
