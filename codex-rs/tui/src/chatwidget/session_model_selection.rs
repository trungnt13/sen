//! Session-only model selections leave durable defaults untouched. Explicit Astra selections retain
//! their originating task and are checked against its effective model when the app applies them.

use super::*;
use crate::bottom_pane::SelectionSecondaryAction;
use crate::keymap::ListAction;
use crate::model_catalog::LUNA_RESERVE_MODEL;
use codex_model_provider_info::OPENAI_PROVIDER_ID;
use codex_protocol::openai_models::NativeRuntime;

/// A final Astra selection whose model transition must be checked while the app applies it.
#[derive(Debug)]
pub(crate) enum AstraModelPickerAction {
    UpdateModel,
    ApplyModelSelection {
        effort: Option<ReasoningEffortConfig>,
    },
    ApplyAdvancedReasoning {
        effort: ReasoningEffortConfig,
    },
    SelectSessionModel {
        effort: Option<ReasoningEffortConfig>,
        service_tier: Option<String>,
    },
}

impl AstraModelPickerAction {
    pub(super) fn into_picker_event(self, thread_id: Option<ThreadId>, model: String) -> AppEvent {
        match thread_id {
            Some(thread_id) => AppEvent::AstraSelectedFromModelPicker {
                thread_id,
                model,
                action: self,
            },
            None => self.into_app_event(model),
        }
    }

    pub(crate) fn into_app_event(self, model: String) -> AppEvent {
        match self {
            Self::UpdateModel => AppEvent::UpdateModel(model),
            Self::ApplyModelSelection { effort } => AppEvent::ApplyModelSelection { model, effort },
            Self::ApplyAdvancedReasoning { effort } => {
                AppEvent::ApplyAdvancedReasoning { model, effort }
            }
            Self::SelectSessionModel {
                effort,
                service_tier,
            } => AppEvent::SelectSessionModel {
                model,
                effort,
                service_tier,
            },
        }
    }
}

impl ChatWidget {
    pub(super) fn picker_external_models(&self) -> &codex_models_manager::ExternalModels {
        match self.thread_params_mode {
            crate::ThreadParamsMode::Embedded => &self.config.external_models,
            crate::ThreadParamsMode::Remote | crate::ThreadParamsMode::Cloud => {
                &self.model_catalog.external_models
            }
        }
    }

    pub(crate) fn model_selection_needs_new_session(&self, model: &str) -> bool {
        let current_model = self.current_model();
        if current_model == model {
            return false;
        }
        let external_models = self.picker_external_models();
        let catalog_provider = self.model_catalog.provider();
        let thread_provider = self
            .thread_id()
            .map(|_| self.config.model_provider_id.as_str());
        let current_provider = thread_provider
            .or_else(|| external_models.provider_for_model(current_model))
            .or(catalog_provider);
        let target_provider = thread_provider
            .filter(|_| self.thread_params_mode == crate::ThreadParamsMode::Embedded)
            .and_then(|_| self.config.model_route_id(current_model, model).ok())
            .or_else(|| external_models.provider_for_model(model))
            .or_else(|| {
                if NativeRuntime::for_model(model).is_some() {
                    current_provider
                } else if self.thread_params_mode == crate::ThreadParamsMode::Remote
                    && current_provider
                        .is_some_and(|provider| self.has_bound_picker_catalog(provider))
                {
                    self.model_catalog.default_provider().or(current_provider)
                } else {
                    catalog_provider.or(thread_provider)
                }
            });
        current_provider != target_provider
            || NativeRuntime::model_change_requires_new_thread(current_model, model)
            // A temporary Antigravity process cannot reopen with another model.
            || (self.active_side_conversation
                && self.current_rollout_path.is_none()
                && current_model.starts_with("agy/")
                && model.starts_with("agy/"))
    }

    fn has_bound_picker_catalog(&self, provider: &str) -> bool {
        provider != OPENAI_PROVIDER_ID
            && (codex_models_manager::provider_has_model_bindings(provider)
                || self
                    .picker_external_models()
                    .provider_has_model_bindings(provider))
    }

    pub(crate) fn model_picker_presets(&self) -> impl Iterator<Item = &ModelPreset> {
        let active = self.model_catalog.models();
        // Bound catalogs hide the global picker. Keep known destinations selectable
        // without applying their metadata to the active provider's status and controls.
        let base = self
            .switch_catalog()
            .map_or(&[][..], |provider| self.model_catalog.models_for(&provider));
        active.iter().chain(
            base.iter()
                .filter(move |model| !active.iter().any(|entry| entry.model == model.model)),
        )
    }

    /// The catalog that lists other providers' models, if the active one does not.
    /// `None` inside is the server's unfiltered list, needed when the default is also bound.
    fn switch_catalog(&self) -> Option<Option<String>> {
        if self.thread_params_mode == crate::ThreadParamsMode::Cloud
            || !self.has_bound_picker_catalog(&self.config.model_provider_id)
        {
            return None;
        }
        Some(
            self.model_catalog
                .default_provider()
                .filter(|provider| !self.has_bound_picker_catalog(provider))
                .map(str::to_owned),
        )
    }

    pub(crate) fn invalidate_provider_models(&mut self, provider: &str) -> bool {
        let active = self
            .model_catalog
            .provider()
            .is_none_or(|id| id == provider);
        let switch = self
            .switch_catalog()
            .is_some_and(|id| id.as_deref().is_none_or(|id| id == provider));
        let catalog = Arc::make_mut(&mut self.model_catalog);
        catalog.invalidate_provider(provider);
        if switch {
            self.switch_models_request_id = None;
        }
        if active || switch {
            catalog.picker_generation = uuid::Uuid::new_v4();
            // The replacement fetch owns any pending input hold. Keep the parent
            // picker and its selection, but discard actions built from old rows.
            self.model_popup_request_id = None;
            let had_popup = !self.no_modal_or_popup_active();
            while self
                .bottom_pane
                .dismiss_view_by_id(super::model_popups::MODEL_OPTIONS_VIEW_ID)
            {}
            // Retained rows need actions for the new generation even if discovery fails.
            if self.model_picker_presets().next().is_some() {
                self.refresh_open_model_picker();
            }
            if had_popup && self.no_modal_or_popup_active() {
                self.app_event_tx.send(AppEvent::SettingsSelectionClosed);
            }
            self.sync_model_commands();
        }
        active || switch
    }

    /// Starts one load of the missing list. Clearing account models invalidates it.
    pub(crate) fn request_switch_models(&mut self) -> Option<(uuid::Uuid, Option<String>)> {
        let provider = self.switch_catalog()?;
        if !self.model_catalog.models_for(&provider).is_empty() {
            return None;
        }
        let request_id = uuid::Uuid::new_v4();
        self.switch_models_request_id = Some(request_id);
        Some((request_id, provider))
    }

    pub(crate) fn on_switch_models_loaded(
        &mut self,
        request_id: uuid::Uuid,
        provider: Option<String>,
        models: Vec<ModelPreset>,
    ) {
        if self.switch_models_request_id == Some(request_id) {
            self.switch_models_request_id = None;
            // The chat may have moved to this provider, whose own refresh is newer.
            if self.switch_catalog().as_ref() != Some(&provider) {
                return;
            }
            Arc::make_mut(&mut self.model_catalog).set_models_for(provider, models);
            self.refresh_open_model_picker();
        }
    }

    pub(crate) fn supports_model_window_switch(&self, model: &str) -> bool {
        !self.blocks_direct_input
            && !self.read_only_history
            && (self.active_side_conversation || self.current_rollout_path.is_some())
            && self.thread_params_mode != crate::ThreadParamsMode::Cloud
            && self.current_model() != LUNA_RESERVE_MODEL
            && model != LUNA_RESERVE_MODEL
            && self.model_selection_needs_new_session(model)
    }

    pub(crate) fn confirm_model_window_switch(
        &mut self,
        thread_id: ThreadId,
        model: String,
        effort: Option<ReasoningEffortConfig>,
        service_tier: Option<String>,
    ) {
        let mut subtitle = if self.active_side_conversation {
            format!(
                "Switch to {model} in this Side chat. The transcript stays here. The model receives a size-limited copy of the messages, without tool output. The main chat does not change."
            )
        } else {
            format!(
                "Switch to {model} in this chat. The transcript stays here, but the model starts with a fresh context window."
            )
        };
        if matches!(
            NativeRuntime::for_model(&model),
            Some((NativeRuntime::Agy, _))
        ) {
            subtitle.push_str(" Antigravity requires Full Access. Its built-in tools run outside SEN approvals, Guardian, strict Code Mode Only, project trust, and shell or network policies.");
        }
        let (title, action) = if self.active_side_conversation {
            ("Switch model in this Side chat?", "Switch model")
        } else {
            (
                "Switch model in this chat?",
                "Switch and start a fresh context window",
            )
        };
        let from_model = self.current_model().to_owned();
        let scoped = self.scope_model_picker_event();
        let input_hold = self.pause_input_for_resume_handoff();
        self.bottom_pane.show_selection_view(SelectionViewParams {
            title: Some(title.into()),
            subtitle: Some(subtitle),
            items: vec![SelectionItem {
                name: action.into(),
                dismiss_on_select: true,
                actions: vec![Box::new(move |tx| {
                    tx.send(scoped(AppEvent::SwitchModelWindow {
                        thread_id,
                        from_model: from_model.clone(),
                        model: model.clone(),
                        effort: effort.clone(),
                        service_tier: service_tier.clone(),
                        input_hold: Arc::clone(&input_hold),
                    }))
                })],
                ..Default::default()
            }],
            ..SelectionViewParams::picker()
        });
    }

    pub(crate) fn confirm_model_session(
        &mut self,
        model: String,
        effort: Option<ReasoningEffortConfig>,
        service_tier: Option<String>,
    ) {
        let thread_id = self.thread_id();
        self.bottom_pane.show_selection_view(SelectionViewParams {
            title: Some("Start a new session?".to_string()),
            subtitle: Some(format!("Use {model} with its configured provider or native runtime. The current session stays saved, and any available chat history is carried into the new session.")),
            items: vec![SelectionItem {
                name: "Start new session".to_string(),
                dismiss_on_select: true,
                actions: vec![Box::new(move |tx| tx.send(AppEvent::StartModelSession {
                    thread_id,
                    model: model.clone(),
                    effort: effort.clone(),
                    service_tier: service_tier.clone(),
                    confirmed: true,
                }))],
                ..Default::default()
            }],
            ..SelectionViewParams::picker()
        });
    }

    pub(crate) fn model_session_has_context(&self) -> bool {
        self.turn_lifecycle.has_turn_history
            || self.forked_from.is_some()
            || self.active_side_conversation
    }

    pub(super) fn model_selection_is_session_only(&self) -> bool {
        self.active_side_conversation
            || !self.model_catalog.is_default_provider()
            || (self.model_catalog.provider().is_none()
                && self.thread_params_mode != crate::ThreadParamsMode::Cloud)
    }

    pub(crate) fn side_model_selection_error(&self, preset: &ModelPreset) -> Option<&'static str> {
        if !self.active_side_conversation {
            return None;
        }
        if self.restrict_model_picker_to_luna_reserve() && preset.model != LUNA_RESERVE_MODEL {
            return Some("Other models are unavailable while using Reserve.");
        }
        if self.model_selection_needs_new_session(&preset.model)
            && !self.supports_model_window_switch(&preset.model)
        {
            return Some("This Side chat cannot switch to a model from another provider.");
        }
        None
    }

    pub(super) fn session_model_shortcut(
        &self,
        model: String,
        effort: Option<ReasoningEffortConfig>,
    ) -> Option<SelectionSecondaryAction> {
        if codex_protocol::openai_models::is_native_runtime_model(&model)
            || self.model_selection_needs_new_session(&model)
        {
            return None;
        }
        // Reserve selections are already session-only.
        if model == LUNA_RESERVE_MODEL {
            return None;
        }
        let key = key_hint::plain(KeyCode::Char('s'));
        let keymap = self.bottom_pane.list_keymap();
        let mut hints = Vec::new();
        if let Some(accept) = keymap.primary_hint(ListAction::Accept) {
            let label = if self.model_selection_is_session_only() {
                " session"
            } else if effort == Some(ReasoningEffortConfig::Ultra) {
                " apply · "
            } else {
                " default · "
            };
            hints.extend([accept.into(), label.dim()]);
        }
        if !self.model_selection_is_session_only() || hints.is_empty() {
            hints.extend([key.into(), " session".dim()]);
        }
        if let Some(cancel) = keymap.primary_hint(ListAction::Cancel) {
            hints.extend([" · ".dim(), cancel.into(), " back".dim()]);
        }
        Some(SelectionSecondaryAction {
            key,
            footer_hint: hints.into(),
            action: self.select_session_model_action(model, effort),
        })
    }

    pub(super) fn select_session_model_action(
        &self,
        model: String,
        effort: Option<ReasoningEffortConfig>,
    ) -> SelectionAction {
        let warning = effort
            .as_ref()
            .and_then(|effort| self.ultra_reasoning_concurrency_warning(effort));
        let sparkle_thread = self.sparkle_thread_for_picker_action(&model);
        let scoped = self.scope_model_picker_event();
        Box::new(move |tx| {
            tx.send(scoped(
                AstraModelPickerAction::SelectSessionModel {
                    effort: effort.clone(),
                    service_tier: None,
                }
                .into_picker_event(sparkle_thread, model.clone()),
            ));
            if let Some(warning) = warning.clone() {
                tx.send(scoped(AppEvent::InsertHistoryCell(Box::new(
                    history_cell::new_warning_event(warning),
                ))));
            }
        })
    }
}
