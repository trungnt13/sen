//! An explicit idle model switch keeps the SEN thread but not the provider conversation.
use super::CompactedHistoryInstallation;
use super::session::Session;
use super::session::SessionSettingsCommit;
use super::step_settings::StepSettingsUpdate;
use super::token_budget::ContextWindowAction;
use crate::compact::CompactedHistoryMetadata;
use crate::compact::CompactionWindow;
use codex_protocol::error::CodexErr;
use codex_protocol::error::Result as CodexResult;
use codex_protocol::openai_models::ModelOrigin;
use codex_protocol::openai_models::NativeRuntime;
use codex_protocol::protocol::ThreadSettingsOverrides;
use std::sync::Arc;

impl Session {
    /// Called only by standalone settings submissions, under the settings persistence permit.
    #[tracing::instrument(skip_all)]
    #[expect(
        clippy::await_holding_invalid_type,
        reason = "exclude turn admission until the new window is durable"
    )]
    pub(super) async fn provider_window(
        &self,
        request: &ThreadSettingsOverrides,
    ) -> CodexResult<Option<SessionSettingsCommit>> {
        let Some(model) = request.model.as_deref() else {
            return Ok(None);
        };
        let mut configuration = self.state.lock().await.session_configuration.clone();
        let current = configuration.step_settings.collaboration_mode.model();
        if !NativeRuntime::model_change_requires_new_thread(current, model) {
            return Ok(None);
        }
        let config = &configuration.original_config_do_not_use;
        if configuration.session_source.is_non_root_agent()
            || configuration.root_capabilities_restricted
            || crate::thread_manager::is_side_source(configuration.thread_source.as_ref())
            || config.ephemeral
            || config.model_provider_id != codex_model_provider_info::OPENAI_PROVIDER_ID
            || [current, model].iter().any(|id| {
                matches!(
                    NativeRuntime::for_model(id),
                    Some((NativeRuntime::CursorAgent, _))
                ) || config.external_models.provider_for_model(id).is_some()
            })
        {
            return Err(CodexErr::InvalidRequest(
                "This runtime change requires a separate saved chat".into(),
            ));
        }
        if *request
            != (ThreadSettingsOverrides {
                model: request.model.clone(),
                effort: request.effort.clone(),
                service_tier: request.service_tier.clone(),
                ..Default::default()
            })
        {
            return Err(CodexErr::InvalidRequest(
                "Change only model, effort and service tier during a provider handoff".into(),
            ));
        }
        self.conversation.check_history_recovery()?;
        config
            .config_layer_stack
            .requirements_toml()
            .check_native_model(model)?;
        if model.starts_with("agy/")
            && (config.multi_agent_v2.disable_native_tools
                || self
                    .services
                    .thread_extension_data
                    .get::<crate::McpServersDisabled>()
                    .is_some())
        {
            return Err(CodexErr::InvalidRequest(
                "Antigravity requires native tools".into(),
            ));
        }
        let mut settings = configuration
            .step_settings
            .apply_in_new_window(
                &StepSettingsUpdate {
                    model: request.model.clone(),
                    effort: Some(request.effort.clone().flatten()),
                    service_tier: request.service_tier.clone(),
                    ..Default::default()
                },
                &configuration.step_settings_constraints(&configuration.environments),
            )
            .map_err(|error| CodexErr::InvalidRequest(error.to_string()))?;
        settings.effort_before_override = None;
        configuration.step_settings = Arc::new(settings);
        let turn = Box::pin(self.new_startup_prewarm_turn_from_configuration(
            super::new_submission_id(),
            configuration.clone(),
        ))
        .await;
        if turn.realtime_active
            || !self.allows_auto_compaction()
            || turn.model_info().origin == ModelOrigin::Synthetic
            || turn.context_window_action(turn.model_info()) != ContextWindowAction::ResetWithNotes
        {
            return Err(CodexErr::InvalidRequest(
                "Provider handoff requires an idle saved Memento chat and a catalog model".into(),
            ));
        }
        if let Some(effort) = turn.initial_settings.effective_reasoning_effort() {
            codex_protocol::openai_models::ensure_reasoning_effort_supported(
                model,
                turn.model_info()
                    .supported_reasoning_levels
                    .iter()
                    .map(|preset| &preset.effort),
                &effort,
            )
            .map_err(CodexErr::InvalidRequest)?;
        }
        // Injection can publish an initial prefix before the first turn. Never
        // wait on an injector which itself needs our settings persistence permit.
        let _injection = self.input_queue.history_injection.try_lock().map_err(|_| {
            CodexErr::InvalidRequest("History injection in progress; retry the switch".into())
        })?;
        let active = self.active_turn.lock().await;
        if active.is_some() || !self.worker_slots().is_released() {
            return Err(CodexErr::InvalidRequest(
                "Finish the current turn before switching runtimes".into(),
            ));
        }
        self.flush_rollout().await?;
        let store = self
            .services
            .thread_store
            .as_any()
            .downcast_ref::<codex_thread_store::LocalThreadStore>()
            .ok_or_else(|| {
                CodexErr::InvalidRequest("Provider handoff requires local history".into())
            })?;
        if !matches!(
            Box::pin(store.memento_history_readable(self.thread_id())).await,
            Ok(true)
        ) {
            return Err(CodexErr::InvalidRequest(
                "Cannot recover the current window; keeping this provider".into(),
            ));
        }
        if matches!(
            self.state.lock().await.base_instructions_provenance,
            Some(codex_protocol::models::BaseInstructionsProvenance::Model { .. })
        ) {
            configuration.base_instructions =
                codex_prompts::render_model_instructions(turn.model_info());
        }
        let native = crate::external_runtime::prepare_handoff(self, &turn)
            .await
            .map_err(|error| CodexErr::InvalidRequest(error.to_string()))?;
        let mut commit = SessionSettingsCommit {
            snapshot: configuration.thread_settings_snapshot(&configuration.environments),
            configuration,
            host_acceptance: None,
        };
        // Materialize the destination's instructions, notes and roster on its first real turn.
        let metadata = CompactedHistoryMetadata {
            input_goal_ids: Default::default(),
            message: String::new(),
            window: CompactionWindow::Planned(self.plan_compaction_window_ids().await),
            compaction_response_id: None,
            compaction_model_hash: None,
            reviewer_compaction_hash: None,
        };
        if !Box::pin(self.replace_compacted_history(
            Vec::new(),
            turn.context_item_with_mode(/*collaboration_mode*/ None),
            Default::default(),
            Default::default(),
            CompactedHistoryInstallation::ProviderWindow(metadata, &commit),
        ))
        .await
        {
            return Err(CodexErr::InvalidRequest(
                "Could not confirm provider handoff; reopen the chat".into(),
            ));
        }
        self.set_native_context_model(&turn, /*reported*/ None);
        self.invalidate_system1();
        native.commit();
        drop(active);
        commit.host_acceptance = crate::agent::host::propagate_config_update(
            self,
            crate::agent::api::AgentConfigUpdate::ServiceTier(commit.snapshot.service_tier.clone()),
        );
        Ok(Some(commit))
    }
}
