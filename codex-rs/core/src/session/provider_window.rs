//! An explicit idle model switch keeps the SEN thread but not the provider conversation.
use super::CompactedHistoryInstallation;
use super::session::Session;
use super::session::SessionSettingsCommit;
use super::step_settings::StepSettingsUpdate;
use crate::compact::CompactedHistoryMetadata;
use crate::compact::CompactionWindow;
use codex_protocol::error::CodexErr;
use codex_protocol::error::Result as CodexResult;
use codex_protocol::openai_models::InputModality;
use codex_protocol::openai_models::ModelOrigin;
use codex_protocol::openai_models::NativeRuntime;
use codex_protocol::protocol::Event;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::ThreadSettingsOverrides;
use codex_protocol::protocol::WarningEvent;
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
        if current == model {
            return Ok(None);
        }
        let source = Arc::clone(&configuration.original_config_do_not_use);
        let provider = source
            .model_route_id(current, model)
            .map_err(|error| CodexErr::InvalidRequest(error.to_string()))?;
        let change_provider = provider != source.model_provider_id;
        let change_runtime = NativeRuntime::model_change_requires_new_thread(current, model);
        // A temporary Antigravity process has no saved conversation to reopen with another model.
        let restart_agy =
            source.ephemeral && current.starts_with("agy/") && model.starts_with("agy/");
        if !change_provider && !change_runtime && !restart_agy {
            return Ok(None);
        }
        let side = crate::thread_manager::is_side_source(configuration.thread_source.as_ref());
        if configuration.session_source.is_non_root_agent()
            || configuration.root_capabilities_restricted
            || (source.ephemeral && !side)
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
        let mut destination = (*source).clone();
        destination.model = Some(model.to_owned());
        let native = NativeRuntime::for_model(model).map(|(runtime, _)| runtime);
        if let Some(configured) = self
            .services
            .thread_extension_data
            .get::<crate::external_runtime::SideAgentToolsDisabled>()
        {
            destination.multi_agent_v2.disable_native_tools =
                configured.0 || native == Some(NativeRuntime::ClaudeCode);
        }
        let active_route = self.services.inference();
        let route = if change_provider {
            destination
                .switch_routed_model_provider(provider)
                .map_err(|error| CodexErr::InvalidRequest(error.to_string()))?;
            let manager = self.services.local_agent_runtime.upgrade()?;
            let catalog = manager.models_for_child_config(&destination, self).await;
            let auth = self
                .services
                .thread_extension_data
                .get::<codex_model_provider::ProviderAuthContext>()
                .ok_or_else(|| {
                    CodexErr::InvalidRequest("Missing thread provider credentials".into())
                })?;
            configuration.provider = auth.model_provider(destination.model_provider.clone());
            configuration.model_info_overrides = destination.to_models_manager_config().into();
            let policy = crate::cyber_access_program::SessionPolicy::for_session(
                &destination,
                &configuration.session_source,
                self.isolation,
                &catalog,
            );
            Arc::new(crate::state::Inference {
                client: active_route.client.for_provider(
                    Arc::clone(&configuration.provider),
                    &destination,
                    policy,
                ),
                catalog,
            })
        } else {
            active_route
        };
        configuration.original_config_do_not_use = Arc::new(destination);
        let config = &configuration.original_config_do_not_use;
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
                    service_tier: Some(request.service_tier.clone().flatten()),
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
            &route.catalog,
        ))
        .await;
        if turn.realtime_active
            || !self.allows_auto_compaction()
            || turn.model_info().origin == ModelOrigin::Synthetic
            || (!side
                && (!turn.local_notes_available(turn.model_info())
                    || (turn.model_info().resolved_context_window().is_none()
                        && !crate::external_runtime::is_native_model(&turn.model_info().slug))))
        {
            let message = if side {
                "Switching providers requires an idle Side chat and a model from the model list"
            } else {
                "Provider handoff requires an idle saved Memento chat and a catalog model"
            };
            return Err(CodexErr::InvalidRequest(message.into()));
        }
        if let Some(tier) = configuration.step_settings.service_tier.as_deref() {
            crate::agent::child_config::validate_requested_service_tier(
                config,
                turn.model_info(),
                tier,
            )
            .map_err(CodexErr::InvalidRequest)?;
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
        if active.is_some()
            || !self.worker_slots().is_released()
            || !self.state.lock().await.async_compaction.tasks.is_empty()
        {
            return Err(CodexErr::InvalidRequest(
                "Finish the current turn before switching runtimes".into(),
            ));
        }
        if change_provider {
            route
                .client
                .inherit_billing_choice(&self.services.inference().client);
        }
        self.flush_rollout().await?;
        // A Side cannot rely on its own notes to recover the parent reference or its boundary.
        let mut items = if side {
            crate::handoff::project_side_switch(
                self.clone_history().await.annotated_items(),
                config.handoff.max_history_bytes.get(),
                native.is_some(),
                turn.model_info()
                    .input_modalities
                    .contains(&InputModality::Image),
            )?
        } else {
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
            Vec::new()
        };
        if matches!(
            self.state.lock().await.base_instructions_provenance,
            Some(codex_protocol::models::BaseInstructionsProvenance::Model { .. })
        ) {
            configuration.base_instructions =
                codex_prompts::render_model_instructions(turn.model_info()).into();
        }
        if let Some(prewarm) = self.take_session_startup_prewarm().await {
            prewarm.abort().await;
        }
        let native = if change_runtime || restart_agy {
            Some(
                crate::external_runtime::prepare_handoff(self, &turn)
                    .await
                    .map_err(|error| CodexErr::InvalidRequest(error.to_string()))?,
            )
        } else {
            None
        };
        // The Side projection contains only its conversation, not its own pending mail.
        if let Some(native) = &native {
            items.extend_from_slice(&native.unread);
        } else {
            let history = self.shared_history_items().await;
            let sampled = crate::context_manager::sampled_through(&history);
            items.extend(
                crate::external_runtime::unread_mail(&history, sampled)
                    .map(|(_, item)| item.clone()),
            );
        }
        let previous_config = Box::new(Self::build_effective_session_config(
            &self.state.lock().await.session_configuration,
        ));
        let mut commit = SessionSettingsCommit {
            effort_revision: None,
            snapshot: configuration.thread_settings_snapshot(&configuration.environments),
            configuration,
            host_acceptance: None,
        };
        // Materialize the destination's instructions, notes and roster on its first real turn.
        let metadata = CompactedHistoryMetadata {
            input_goal_ids: Default::default(),
            message: String::new(),
            window: CompactionWindow::Planned(self.plan_compaction_window_ids().await),
            transition: codex_history::ContextTransition {
                kind: codex_history::ContextTransitionKind::Reset,
                actor: codex_history::ContextTransitionActor::Manual,
            },
            compaction_response_id: None,
            compaction_model_hash: None,
            reviewer_compaction_hash: None,
        };
        if !Box::pin(self.replace_compacted_history(
            items,
            turn.context_item_with_mode(/*collaboration_mode*/ None),
            Default::default(),
            Default::default(),
            CompactedHistoryInstallation::ProviderWindow(metadata, &commit, &source, route),
        ))
        .await
        {
            return Err(CodexErr::InvalidRequest(
                "Could not confirm provider handoff; reopen the chat".into(),
            ));
        }
        // Extensions cache provider tools and transport. Refresh them before admitting a turn.
        self.emit_config_changed_contributors(
            Some(&previous_config),
            Some(&Self::build_effective_session_config(&commit.configuration)),
        );
        self.set_native_context_model(&turn, /*reported*/ None);
        self.invalidate_system1();
        if let Some(native) = native {
            native.commit();
        }
        // A handoff keeps the live System1 mode; startup checks will not run again.
        if let Some(reason) = commit.configuration.system1_provider_block_reason()
            && self.system1_enabled(source.system1.enabled)
        {
            self.publish_system1_enabled(/*enabled*/ false, "provider_handoff")
                .await;
            self.send_event_raw_without_materializing_rollout(
                Event {
                    id: super::new_submission_id(),
                    msg: EventMsg::Warning(WarningEvent {
                        message: reason.to_owned(),
                    }),
                },
                /*metadata*/ None,
            )
            .await;
        }
        drop(active);
        commit.host_acceptance = crate::agent::host::propagate_config_update(
            self,
            crate::agent::api::AgentConfigUpdate::ServiceTier(commit.snapshot.service_tier.clone()),
        );
        Ok(Some(commit))
    }
}
