//! Apply complete session model choices after server acceptance, separately from saved defaults.
//!
//! A successful config write can still be overridden. Report that distinction without
//! replacing the active task's explicit selection with launch-time configuration.

use super::App;
use super::model_welcome::launch::skipped_upgrade;
use crate::app_server_session::AppServerSession;
use crate::app_server_session::ThreadParamsMode;
use crate::app_server_session::ThreadSettingsOwner;
use crate::config_update::replace_config_value;
use crate::service_tier_resolution;
use codex_app_server_client::AppServerRequestHandle;
use codex_app_server_protocol::ConfigEdit;
use codex_app_server_protocol::WriteStatus;
use codex_protocol::config_types::ModeKind;
use codex_protocol::config_types::SERVICE_TIER_DEFAULT_REQUEST_VALUE;
use codex_protocol::config_types::ServiceTier;
use codex_protocol::openai_models::MODEL_SPECIALTY_CYBER;
use codex_protocol::openai_models::ReasoningEffort;
use color_eyre::eyre::Result;

impl App {
    pub(super) async fn apply_default_model_selection(
        &mut self,
        app_server: &mut AppServerSession,
        model: String,
        effort: Option<ReasoningEffort>,
    ) {
        if self
            .active_thread_model_setting_update_params(model.clone())
            .is_some_and(|params| params.permissions.is_some())
            && self.reject_pending_permission_change()
        {
            return;
        }
        let model_changed = self.chat_widget.current_model() != model
            || self.chat_widget.current_collaboration_mode().model() != model;
        if model_changed {
            self.chat_widget.set_model(&model);
            self.sync_active_thread_model_setting(app_server, model.clone(), /*effort*/ None)
                .await;
            self.sync_active_thread_service_tier_to_cached_session()
                .await;
        }
        self.on_update_reasoning_effort(effort.clone());
        self.sync_active_thread_reasoning_setting(app_server, effort.clone())
            .await;
        self.persist_default_model_selection(app_server.request_handle(), model, effort)
            .await;
    }

    pub(super) async fn persist_default_model_selection(
        &mut self,
        request_handle: AppServerRequestHandle,
        model: String,
        effort: Option<ReasoningEffort>,
    ) {
        self.request_follow_transcript();
        match self
            .persist_model_defaults(
                request_handle,
                crate::config_update::build_model_selection_edits(model.as_str(), effort.as_ref()),
                "default model and reasoning effort",
            )
            .await
        {
            Ok(()) => {
                let effort_label = effort
                    .as_ref()
                    .map(std::string::ToString::to_string)
                    .unwrap_or_else(|| "default".to_string());
                tracing::info!("Selected model: {model}, Selected effort: {effort_label}");
                let mut message = format!("Model changed to {model}");
                if let Some(label) = Self::reasoning_label_for(&model, effort.as_ref()) {
                    message.push(' ');
                    message.push_str(&label);
                }
                self.chat_widget.add_info_message(message, /*hint*/ None);
            }
            Err(err) => {
                let error = crate::config_update::format_config_error(&err);
                tracing::error!(error = %error, "failed to persist model selection");
                self.chat_widget
                    .add_error_message(format!("Failed to save default model: {error}"));
            }
        }
    }

    pub(super) async fn select_session_model(
        &mut self,
        app_server: &mut AppServerSession,
        model: String,
        effort: Option<ReasoningEffort>,
        service_tier: Option<String>,
    ) {
        let side_chat = self.chat_widget.side_conversation_active();
        if side_chat {
            let Some(preset) = self
                .model_catalog
                .models()
                .iter()
                .find(|preset| preset.model == model)
            else {
                self.chat_widget.add_error_message(format!(
                    "Model '{model}' is unavailable. Use /model to see available models."
                ));
                return;
            };
            if let Some(message) = self.chat_widget.side_model_selection_error(preset) {
                self.chat_widget.add_error_message(message.into());
                return;
            }
        }
        if app_server.thread_params_mode() == ThreadParamsMode::Cloud {
            let Some(thread_id) = self
                .active_thread_id()
                .filter(|id| Some(*id) == self.chat_widget.thread_id())
            else {
                self.chat_widget.add_error_message(
                    "Open the Cloud conversation before choosing a model.".into(),
                );
                return;
            };
            let preset = self.model_catalog.models().iter().find(|preset| {
                preset.model == model
                    && effort.as_ref().is_none_or(|effort| {
                        *effort == preset.default_reasoning_effort
                            || preset
                                .supported_reasoning_efforts
                                .iter()
                                .any(|preset| &preset.effort == effort)
                    })
                    && preset.model_specialty.as_deref() != Some(MODEL_SPECIALTY_CYBER)
            });
            let Some(preset) = preset.filter(|_| {
                service_tier.is_none() && model != crate::model_catalog::LUNA_RESERVE_MODEL
            }) else {
                self.chat_widget.add_error_message(
                    "Choose a supported Cloud model and effort at the current speed.".into(),
                );
                return;
            };
            let message =
                session_model_confirmation(&model, effort.as_ref(), service_tier.as_deref());
            match app_server.stage_cloud_model_selection(thread_id, preset, effort) {
                Ok(dropped_tier) => {
                    self.chat_widget.sync_model_commands();
                    self.chat_widget.refresh_status_surfaces();
                    self.chat_widget.add_info_message(message, /*hint*/ None);
                    if let Some(tier) = dropped_tier {
                        let tier = if tier == "priority" { "fast" } else { &tier };
                        self.chat_widget.add_warning_message(format!(
                            "{model} does not support {tier} speed. Cleared the pending speed change."
                        ));
                    }
                }
                Err(()) => self.chat_widget.add_error_message(
                    "The Cloud account changed. Reopen the conversation before choosing a model."
                        .into(),
                ),
            }
            return;
        }
        let upgrade = false;
        if let Some(message) = self
            .apply_local_session_model(app_server, model, effort, service_tier, upgrade)
            .await
        {
            self.chat_widget.add_info_message(message, /*hint*/ None);
        }
    }

    /// The picker writes a receipt to history. The welcome confirms in place.
    pub(super) async fn apply_local_session_model(
        &mut self,
        app_server: &mut AppServerSession,
        model: String,
        effort: Option<ReasoningEffort>,
        service_tier: Option<String>,
        upgrade: bool,
    ) -> Option<String> {
        // Changing effort or speed for the effective model must preserve permissions.
        let model_changed = self.chat_widget.current_model() != model;
        let params = if model_changed {
            self.active_thread_model_setting_update_params(model.clone())
        } else {
            self.active_thread_reasoning_setting_update_params(effort.clone())
        };
        if let Some(mut params) = params {
            if params.permissions.is_some() && self.reject_pending_permission_change() {
                return None;
            }
            params.effort = effort.clone();
            params.collaboration_mode = Some(
                self.chat_widget
                    .effective_collaboration_mode()
                    .with_updates(
                        Some(model.clone()),
                        Some(effort.clone()),
                        /*developer_instructions*/ None,
                    ),
            );
            params.service_tier = match service_tier.as_ref() {
                Some(tier) => Some(Some(tier.clone())),
                None => service_tier_resolution::service_tier_update_for_core(
                    self.chat_widget.config_ref().service_tier.as_deref(),
                    self.local_settings.notices.fast_default_opt_out,
                    self.chat_widget.config_ref().features.get(),
                    &model,
                    self.model_catalog.models(),
                ),
            };
            if upgrade {
                // A restore can hide an unsupported paid tier. Pin Standard in that case.
                params.collaboration_mode = None;
                let standard = Some(SERVICE_TIER_DEFAULT_REQUEST_VALUE);
                params.service_tier = params.service_tier.filter(|s| s.as_deref() == standard);
            }
            if !self.send_model_settings_update(app_server, params).await {
                if app_server.thread_settings_update_supported {
                    return None;
                }
                if self.chat_widget.side_conversation_active() {
                    self.chat_widget.add_error_message(
                        "Changing a Side chat's model requires app-server thread settings support."
                            .into(),
                    );
                    return None;
                }
                if app_server.thread_params_mode().settings_owner() == ThreadSettingsOwner::Server {
                    self.chat_widget.add_error_message(
                        "This cloud conversation does not support changing its model from the TUI."
                            .into(),
                    );
                    return None;
                }
                if service_tier
                    .as_deref()
                    .is_some_and(|tier| tier != SERVICE_TIER_DEFAULT_REQUEST_VALUE)
                    || upgrade
                {
                    self.chat_widget.add_error_message(
                        "Model selection requires an app server with thread/settings/update support."
                            .into(),
                    );
                    return None;
                }
            }
        }
        let in_plan_mode = self.chat_widget.effective_collaboration_mode().mode == ModeKind::Plan;
        let ultra = effort == Some(ReasoningEffort::Ultra);
        let clear_default_ultra = self
            .chat_widget
            .current_collaboration_mode()
            .reasoning_effort()
            == Some(ReasoningEffort::Ultra)
            && self.config.model_reasoning_effort != Some(ReasoningEffort::Ultra);
        let clear_plan_ultra = self.chat_widget.config_ref().plan_mode_reasoning_effort
            == Some(ReasoningEffort::Ultra)
            && self.config.plan_mode_reasoning_effort != Some(ReasoningEffort::Ultra);
        if model_changed {
            self.chat_widget.set_model(&model);
        }
        if !in_plan_mode
            || (self.chat_widget.current_collaboration_mode().model() == model
                && (ultra || clear_default_ultra))
        {
            let default_effort = if in_plan_mode && effort == Some(ReasoningEffort::Persistent) {
                self.config.model_reasoning_effort.clone()
            } else {
                effort.clone()
            };
            self.chat_widget.set_reasoning_effort(default_effort);
        }
        if in_plan_mode || ultra || clear_plan_ultra {
            let plan_effort = if !in_plan_mode && effort == Some(ReasoningEffort::Persistent) {
                self.config.plan_mode_reasoning_effort.clone()
            } else {
                effort.clone()
            };
            self.chat_widget.set_plan_mode_reasoning_effort(plan_effort);
        }
        if let Some(service_tier) = service_tier.as_ref() {
            self.chat_widget
                .set_service_tier(Some(service_tier.clone()));
        }
        self.sync_active_thread_service_tier_to_cached_session()
            .await;
        let message = session_model_confirmation(&model, effort.as_ref(), service_tier.as_deref());
        Some(message)
    }

    /// Saving an older model opts out atomically, even mid-refresh or through Ultra.
    fn opt_out_edit(&self, edits: &mut Vec<ConfigEdit>) -> Option<(String, String)> {
        let choice = edits.iter().find(|e| e.key_path == "model")?;
        let model = choice.value.as_str()?;
        let target = skipped_upgrade(self.chat_widget.model_catalog().models(), model)?;
        if !self.can_choose_launch_default(Some(model)) {
            return None;
        }
        let key = format!(r#"notice.model_migrations."{model}""#);
        let skipped = (model.to_owned(), target.to_owned());
        edits.push(replace_config_value(key, target.into()));
        Some(skipped)
    }

    pub(super) async fn persist_model_defaults(
        &mut self,
        request_handle: AppServerRequestHandle,
        mut edits: Vec<ConfigEdit>,
        setting: &str,
    ) -> Result<()> {
        let declined = self.opt_out_edit(&mut edits);
        let response = crate::config_update::write_config_batch(request_handle, edits).await?;
        let notices = &mut self.local_settings.notices;
        notices.model_migrations.extend(declined);
        if response.status == WriteStatus::OkOverridden {
            self.chat_widget.add_warning_message(format!(
                "Saved {setting}, but a higher-priority configuration layer overrides the saved value."
            ));
        }
        Ok(())
    }
}

fn session_model_confirmation(
    model: &str,
    effort: Option<&ReasoningEffort>,
    service_tier: Option<&str>,
) -> String {
    let mut message = format!("Model changed to {model}");
    if let Some(label) = App::reasoning_label_for(model, effort) {
        message.push(' ');
        message.push_str(&label);
    }
    if let Some(service_tier) = service_tier {
        message.push(' ');
        message.push_str(if service_tier == SERVICE_TIER_DEFAULT_REQUEST_VALUE {
            "standard"
        } else if service_tier == ServiceTier::Fast.request_value() {
            "fast"
        } else {
            service_tier
        });
    }
    message.push_str(" for this session only");
    message
}
