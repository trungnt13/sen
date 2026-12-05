use super::Config;
use codex_model_provider_info::GEMINI_PROVIDER_ID;
use codex_model_provider_info::ModelProviderInfo;
use codex_model_provider_info::OPENAI_PROVIDER_ID;
use codex_model_provider_info::WireApi;
use codex_model_provider_info::catalog_model_provider_defaults;
use std::io;

/// Resolved execution target for a subagent model selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SubagentModelRoute<'a> {
    /// Native runtime (`claude-code/...`, `cursor-agent/...`); owns its own execution.
    NativeRuntime,
    /// HTTP model routed to a concrete configured provider ID.
    Provider(&'a str),
    /// Unbound model routed from a catalog-bound provider to the configured default.
    BaseProvider(&'a str),
}

impl Config {
    pub(crate) fn supports_full_history_spawn(
        &self,
        parent_model: &str,
        child_model: &str,
        child_provider: &str,
    ) -> bool {
        supports_full_history_spawn(
            parent_model,
            &self.model_provider_id,
            child_model,
            child_provider,
        )
    }

    pub(crate) fn validate_full_history_spawn(
        &self,
        parent_model: &str,
        parent_provider: &str,
    ) -> Result<(), String> {
        let child_model = self.model.as_deref().unwrap_or(parent_model);
        let child_provider = &self.model_provider_id;
        if supports_full_history_spawn(parent_model, parent_provider, child_model, child_provider) {
            return Ok(());
        }
        Err(format!(
            "Cannot spawn `{child_model}` ({child_provider}) from `{parent_model}` ({parent_provider}) with fork_turns=\"all\". Use fork_turns=\"none\" and include a handoff package with the task, relevant context, constraints, and findings."
        ))
    }

    /// Keep the configured default when a request only overrides the active provider.
    pub fn set_subagent_base_model_provider_id(&mut self, provider_id: String) {
        self.base_model_provider_id = provider_id;
    }

    /// OpenAI keeps a global catalog even when a model binds to it.
    pub fn has_bound_model_catalog(&self, provider: &str) -> bool {
        provider != OPENAI_PROVIDER_ID
            && (catalog_model_provider_defaults().contains_key(provider)
                || self.external_models.provider_has_model_bindings(provider))
    }

    pub(crate) fn subagent_base_provider(&self) -> Option<(&str, &ModelProviderInfo)> {
        if !self.has_bound_model_catalog(&self.model_provider_id) {
            return None;
        }
        let base_id = self
            .config_layer_stack
            .required_model_provider()
            .unwrap_or(&self.base_model_provider_id);
        if self.has_bound_model_catalog(base_id) {
            return None;
        }
        let provider = self.resolve_catalog_model_provider(base_id).ok()?;
        (!provider.is_removed_cloud_provider()).then_some((base_id, provider))
    }

    /// Resolves how a subagent model reaches an execution target from this parent config.
    pub(crate) fn resolve_subagent_model_route(
        &self,
        model: &str,
    ) -> io::Result<SubagentModelRoute<'_>> {
        if crate::external_runtime::is_native_model(model) {
            self.config_layer_stack
                .requirements_toml()
                .check_native_model(model)?;
            return Ok(SubagentModelRoute::NativeRuntime);
        }
        if let Some(provider_id) = self.external_models.provider_for_model(model) {
            let provider = self.resolve_catalog_model_provider(provider_id)?;
            if provider.is_removed_cloud_provider() {
                return Err(io::Error::other(format!(
                    "Model provider `{provider_id}` is no longer supported. Configure a different model provider."
                )));
            }
            return Ok(SubagentModelRoute::Provider(provider_id));
        }
        if !self.has_bound_model_catalog(&self.model_provider_id) {
            if self
                .config_layer_stack
                .required_model_provider()
                .is_some_and(|required| required != self.model_provider_id)
            {
                return Err(io::Error::other(
                    "Selected model conflicts with the required model provider",
                ));
            }
            if self.model_provider.is_removed_cloud_provider() {
                return Err(io::Error::other(format!(
                    "Model provider `{}` is no longer supported. Configure a different model provider.",
                    self.model_provider_id
                )));
            }
            return Ok(SubagentModelRoute::Provider(
                self.model_provider_id.as_str(),
            ));
        }
        if let Some((base_id, _)) = self.subagent_base_provider() {
            return Ok(SubagentModelRoute::BaseProvider(base_id));
        }
        Err(io::Error::other(format!(
            "Model `{model}` has no binding to provider `{}`; subagents using this catalog-bound provider require a bound model or native runtime. Use a separately configured provider ID for unbound models.",
            self.model_provider_id
        )))
    }

    /// An implicit model selection must stay on the provider already selected for the thread.
    pub fn allows_implicit_model(&self, model: &str) -> bool {
        !crate::external_runtime::is_native_model(model)
            && self
                .external_models
                .provider_for_model(model)
                .is_none_or(|provider| provider == self.model_provider_id)
    }

    pub(crate) fn validate_external_subagent_model(&self) -> io::Result<()> {
        let model = self.model.as_deref().unwrap_or("<default>");
        if model.starts_with("agy/") {
            return Err(io::Error::other(
                "AGY is main-chat only; select a different child model",
            ));
        }
        let provider = self.model_provider_id.as_str();
        if self.has_bound_model_catalog(provider)
            && !self.model.as_deref().is_some_and(|model| {
                crate::external_runtime::is_native_model(model)
                    || self.external_models.provider_for_model(model) == Some(provider)
            })
        {
            return Err(io::Error::other(format!(
                "Model `{model}` has no binding to provider `{provider}`; subagents using this catalog-bound provider require a bound model or native runtime. Use a separately configured provider ID for unbound models."
            )));
        }
        Ok(())
    }

    pub fn apply_external_model_provider(&mut self) -> io::Result<()> {
        if let Some(model) = self.model.as_deref() {
            self.config_layer_stack
                .requirements_toml()
                .check_native_model(model)?;
        }
        if !self.model_provider.is_removed_cloud_provider()
            && let Some(provider_id) = self
                .model
                .as_deref()
                .and_then(|model| self.external_models.provider_for_model(model))
        {
            let provider_id = provider_id.to_owned();
            self.switch_routed_model_provider(&provider_id)?;
        }
        self.check_responses_request_audit_route()
    }

    /// Applies explicit external routes, and routes unbound subagent models back to
    /// the configured base HTTP provider when the parent runs on a catalog-bound provider.
    pub(crate) fn apply_subagent_model_provider(&mut self) -> io::Result<()> {
        if self.model_provider.is_removed_cloud_provider() {
            return Ok(());
        }
        let Some(model) = self.model.as_deref() else {
            return Ok(());
        };
        match self.resolve_subagent_model_route(model)? {
            SubagentModelRoute::BaseProvider(provider_id) => {
                let provider_id = provider_id.to_owned();
                self.switch_routed_model_provider(&provider_id)?;
                self.check_responses_request_audit_route()
            }
            SubagentModelRoute::NativeRuntime | SubagentModelRoute::Provider(_) => {
                self.apply_external_model_provider()
            }
        }
    }

    fn check_responses_request_audit_route(&self) -> io::Result<()> {
        if !codex_api::responses_request_audit_active() {
            return Ok(());
        }
        if self
            .model
            .as_deref()
            .is_some_and(crate::external_runtime::is_native_model)
        {
            return Err(io::Error::other(
                "Responses request audit does not support native runtimes",
            ));
        }
        if self.model_provider.wire_api != WireApi::Responses {
            return Err(io::Error::other(format!(
                "Responses request audit does not support the `{}` wire API",
                self.model_provider.wire_api,
            )));
        }
        Ok(())
    }

    fn switch_routed_model_provider(&mut self, provider_id: &str) -> io::Result<()> {
        let provider = self.resolve_catalog_model_provider(provider_id)?.clone();
        let projected = toml::toml! {
            model = (self.model.as_deref().unwrap_or_default())
            model_provider = provider_id
        };
        let effective = self.config_layer_stack.effective_config();
        if projected
            .iter()
            .any(|(key, value)| effective.get(key) != Some(value))
        {
            let mut layers: Vec<_> = self
                .config_layer_stack
                .all_layers_low_to_high()
                .cloned()
                .collect();
            let layer = codex_config::ConfigLayerEntry::new(
                codex_config::ConfigLayerSource::SessionFlags,
                toml::Value::Table(projected),
            );
            let index = layers.partition_point(|existing| existing.name <= layer.name);
            layers.insert(index, layer);
            self.config_layer_stack = codex_config::ConfigLayerStack::new(
                layers,
                self.config_layer_stack.requirements().clone(),
                self.config_layer_stack.requirements_toml().clone(),
            )?
            .with_cloud_config_binding(self.config_layer_stack.cloud_config_binding().cloned())
            .with_mcp_ema_cancellation(self.config_layer_stack.mcp_ema_cancellation().clone())
            .with_user_and_project_exec_policy_rules_ignored(
                self.config_layer_stack
                    .ignore_user_and_project_exec_policy_rules(),
            );
        }
        self.model_provider_id = provider_id.to_owned();
        self.model_provider = provider;
        Ok(())
    }

    /// Resolves the provider of a bundled model using the same rules as model selection.
    pub fn resolve_catalog_model_provider(
        &self,
        provider_id: &str,
    ) -> io::Result<&ModelProviderInfo> {
        if self
            .config_layer_stack
            .required_model_provider()
            .is_some_and(|required| required != provider_id)
        {
            return Err(io::Error::other(
                "Selected model conflicts with the required model provider",
            ));
        }
        self.config_layer_stack
            .requirements_toml()
            .check_model_provider(provider_id)?;
        let provider = self.model_providers.get(provider_id).ok_or_else(|| {
            io::Error::other(format!("Model provider `{provider_id}` is not configured"))
        })?;
        if provider_id == GEMINI_PROVIDER_ID && provider.wire_api != WireApi::GeminiInteractions {
            return Err(io::Error::other(format!(
                "Model provider `{provider_id}` must use `wire_api = \"gemini_interactions\"` for this model"
            )));
        }
        if provider_id != GEMINI_PROVIDER_ID && provider.wire_api == WireApi::GeminiInteractions {
            return Err(io::Error::other(format!(
                "Gemini Interactions model routes must use `model_provider = \"{GEMINI_PROVIDER_ID}\"`"
            )));
        }
        Ok(provider)
    }
}

fn supports_full_history_spawn(
    parent_model: &str,
    parent_provider: &str,
    child_model: &str,
    child_provider: &str,
) -> bool {
    parent_provider == child_provider
        && !crate::external_runtime::is_native_model(parent_model)
        && !crate::external_runtime::is_native_model(child_model)
}
