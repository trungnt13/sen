//! Restricted updates to a running turn's immutable settings snapshots.

use super::environment::ensure_configs_stay_owner_provided;
use super::environment::environment_has_full_disk_write;
use super::environment::validate_environment_configs;
use super::session::Session;
use super::session::SessionConfiguration;
use super::step_context::StepContext;
use super::step_settings::ResolvedStepSettings;
use super::step_settings::StepSettingsConstraints;
use super::step_settings::StepSettingsUpdate;
use super::system1::SelfReasoningOverride;
use super::system1::SelfReasoningStep;
use super::turn_context::TurnContext;
use crate::config::Config;
use crate::config::ConstraintResult;
use crate::environment_selection::validate_environment_ids_and_cwds;
use crate::exec_policy::AllowPrefixRules;
use crate::state::ActiveTurn;
use crate::state::RunningTask;
use crate::state::TurnState;
use codex_features::Feature;
use codex_protocol::config_types::CollaborationMode;
use codex_protocol::openai_models::CatalogModel;
use codex_protocol::openai_models::MODEL_SPECIALTY_CYBER;
use codex_protocol::openai_models::ModelInfo;
use codex_protocol::openai_models::ModelOrigin;
use codex_protocol::openai_models::ReasoningEffort;
use codex_protocol::protocol::MultiAgentVersion;
use codex_protocol::protocol::TurnEnvironmentSelection;
use codex_protocol::protocol::TurnSettingsUpdate;
use codex_protocol::protocol::TurnSettingsUpdateOutcome;
use std::sync::Arc;
use std::sync::Weak;
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

enum AutomaticEffort<'a> {
    External(&'a super::system1_task::System1DecisionGuard),
    SelfDirected(&'a Arc<SelfReasoningStep>, &'a CancellationToken),
}

mod confirmed;
pub(crate) use confirmed::ProposedSettings;
pub(crate) use confirmed::SettingsDestination;
pub(crate) use confirmed::SettingsOutcome;
pub use confirmed::ThreadSettingsPersistence;
pub(crate) use confirmed::await_settings_host;

/// Temporary restrictions while approvals and Guardian still read the admitted
/// `TurnContext`. Ordinary live authorization is validated separately. Remove
/// these restrictions as their consumers migrate to captured step settings.
fn check_legacy_turn_safety(
    turn_context: &TurnContext,
    current: &ResolvedStepSettings,
    destination: &ResolvedStepSettings,
    live_config: &Config,
) -> Result<(), String> {
    let stack = &live_config.config_layer_stack;
    let requirements = stack.requirements();
    let required_review = requirements
        .auto_review_required_for_model(destination.selected_collaboration_mode().model());
    let admitted_required_review = turn_context
        .config
        .config_layer_stack
        .requirements()
        .auto_review_required_for_model(&turn_context.model_info().slug);
    let ignored_models = stack
        .requirements_toml()
        .auto_review
        .as_ref()
        .and_then(|review| review.ignore_rules.as_ref());
    let ignores_prefix_rules = |model: &ModelInfo| {
        model.model_specialty.as_deref() == Some(MODEL_SPECIALTY_CYBER)
            || ignored_models.is_some_and(|models| models.contains(&model.slug))
    };

    // Approval policy and required-model classification still have consumers
    // using the originating turn. The reviewer is captured separately.
    if destination.constrained_approval_policy() != current.constrained_approval_policy()
        || destination.approval_policy() != turn_context.approval_policy()
    {
        return Err("the destination changes the admitted approval policy".to_string());
    }
    if required_review
        != requirements
            .auto_review_required_for_model(current.selected_collaboration_mode().model())
        || required_review != admitted_required_review
    {
        return Err("the destination changes model-required approval authority".to_string());
    }
    // Command approval continues to use TurnContext::allow_prefix_rules.
    if ignores_prefix_rules(&destination.model_info) != ignores_prefix_rules(&current.model_info)
        || ignores_prefix_rules(&destination.model_info)
            != (turn_context.allow_prefix_rules() == AllowPrefixRules::IgnoreForCyberModel)
    {
        return Err("the destination changes the admitted prefix-rule policy".to_string());
    }

    check_legacy_model_safety(
        turn_context.model_info(),
        &current.model_info,
        &destination.model_info,
    )
}

/// Model-owned portion of the temporary legacy-turn safety check. Ordinary
/// model metadata may differ so diagnostics can expose unmigrated consumers.
fn check_legacy_model_safety(
    admitted: &CatalogModel,
    current: &CatalogModel,
    destination: &CatalogModel,
) -> Result<(), String> {
    if admitted.origin == ModelOrigin::Synthetic || current.origin == ModelOrigin::Synthetic {
        return Err("the active model has only fallback metadata".to_string());
    }
    if destination.origin == ModelOrigin::Synthetic {
        return Err("the destination model has only fallback metadata".to_string());
    }
    let retained_models = [admitted, current];
    // The admitted turn pins its node REPL security and availability settings.
    if retained_models.iter().any(|model| {
        model.computer_use_review_required() != destination.computer_use_review_required()
    }) {
        return Err(
            "the destination changes the admitted node REPL review requirement".to_string(),
        );
    }
    if retained_models
        .iter()
        .any(|model| model.node_repl_disabled != destination.node_repl_disabled)
    {
        return Err(
            "the destination changes the admitted node REPL availability restriction".to_string(),
        );
    }
    Ok(())
}

/// The running task and the settings its next model request will use.
pub(crate) struct LiveTurn {
    pub(crate) turn: Arc<TurnContext>,
    // A later task can reuse the context, but each slot installs at most one task.
    turn_state: Weak<Mutex<TurnState>>,
    pub(crate) current: Arc<ResolvedStepSettings>,
    pub(crate) subagent_limit: Option<usize>,
}

impl LiveTurn {
    // A single before value must describe both this turn and later turns.
    pub(crate) fn matches_chat_effort(&self, chat: &CollaborationMode) -> bool {
        let current = self.current.selected_collaboration_mode();
        current.model() == chat.model()
            && current.settings.reasoning_effort == chat.settings.reasoning_effort
    }

    pub(super) fn task<'a>(&self, active: &'a ActiveTurn) -> Option<&'a RunningTask> {
        if self.turn_state.as_ptr() != Arc::as_ptr(&active.turn_state) {
            return None;
        }
        active
            .task()
            .filter(|task| !task.cancellation_token.is_cancelled())
    }
}

impl Session {
    pub(crate) fn supports_subagent_limit_update(&self, turn: &TurnContext) -> bool {
        turn.multi_agent_version.uses_v2_runtime()
            && match self.host_turn_admission() {
                Some(host) => host
                    .concurrency_limit()
                    .is_some_and(|limit| limit.can_increase()),
                None => self
                    .services
                    .local_agent_runtime
                    .supports_subagent_limit_update(),
            }
    }

    pub(crate) async fn live_turn_settings(&self, turn_id: &str) -> Option<LiveTurn> {
        let active = self.active_turn.lock().await;
        let active = active.as_ref()?;
        let task = active.task()?;
        let turn = &task.turn_context;
        if turn.sub_id != turn_id || task.cancellation_token.is_cancelled() {
            return None;
        }
        // Read both values under the same lock used to apply a proposal.
        Some(LiveTurn {
            turn: Arc::clone(turn),
            turn_state: Arc::downgrade(&active.turn_state),
            current: turn.next_step_settings.load_full(),
            subagent_limit: match turn.multi_agent_version {
                MultiAgentVersion::Disabled => None,
                version => self
                    .services
                    .local_agent_runtime
                    .subagent_limit(&turn.config, version),
            },
        })
    }

    /// Publishes settings to the named, originally captured live task, regardless
    /// of task kind. Publication does not propagate to child sessions or require
    /// the task to sample; consumers using initial settings remain unchanged.
    ///
    /// Updates share the persistent-settings permit through publication.
    #[tracing::instrument(skip_all)]
    pub(super) async fn apply_turn_settings(
        &self,
        turn_id: &str,
        update: TurnSettingsUpdate,
    ) -> TurnSettingsUpdateOutcome {
        let _guard = super::thread_settings::acquire_persistence_lock(self).await;
        self.apply_turn_settings_locked(
            turn_id, update, /*expected_turn_state*/ None, /*automatic_effort*/ None,
        )
        .await
    }

    #[tracing::instrument(skip_all)]
    pub(super) async fn apply_system1_turn_settings(
        &self,
        turn: &TurnContext,
        expected: &Arc<ResolvedStepSettings>,
        expected_turn_state: &Weak<Mutex<TurnState>>,
        guard: &super::system1_task::System1DecisionGuard,
        effort: codex_protocol::openai_models::ReasoningEffort,
    ) -> TurnSettingsUpdateOutcome {
        let Ok(_settings_guard) = self.thread_settings_persistence.try_acquire() else {
            return TurnSettingsUpdateOutcome::TargetUnavailable;
        };
        if self.system1_paused()
            || guard.freshness.is_cancelled()
            || tokio::time::Instant::now() >= guard.deadline
            || !Arc::ptr_eq(&turn.next_step_settings.load_full(), expected)
        {
            return TurnSettingsUpdateOutcome::TargetUnavailable;
        }
        let unchanged = expected.effective_reasoning_effort().as_ref() == Some(&effort);
        let outcome = tokio::time::timeout_at(
            guard.deadline,
            self.apply_turn_settings_locked(
                &turn.sub_id,
                if unchanged {
                    TurnSettingsUpdate::default()
                } else {
                    TurnSettingsUpdate {
                        effort: Some(Some(effort)),
                        ..Default::default()
                    }
                },
                Some(expected_turn_state),
                Some(AutomaticEffort::External(guard)),
            ),
        )
        .await
        .unwrap_or(TurnSettingsUpdateOutcome::TargetUnavailable);
        if outcome == TurnSettingsUpdateOutcome::Applied {
            self.accept_system1_decision(turn, unchanged);
            self.publish_system1_error(
                super::system1::health::System1HealthUpdate::Decision(/*error*/ None),
                /*generation*/ None,
                /*guard*/ None,
            )
            .await;
        }
        outcome
    }

    #[tracing::instrument(skip_all)]
    pub(super) async fn apply_self_reasoning_effort(
        &self,
        step: &StepContext,
        captured: &Arc<SelfReasoningStep>,
        effort: ReasoningEffort,
    ) -> TurnSettingsUpdateOutcome {
        let Ok(_settings_guard) = self.thread_settings_persistence.try_acquire() else {
            return TurnSettingsUpdateOutcome::TargetUnavailable;
        };
        let turn = &step.turn;
        if !captured.revision.matches(self, turn)
            || step.turn_cancellation.is_cancelled()
            || !self.self_reasoning_effort_allowed(turn, &captured.expected.model_info, &effort)
        {
            return TurnSettingsUpdateOutcome::TargetUnavailable;
        }
        let effort = (captured.expected.effective_reasoning_effort().as_ref() != Some(&effort))
            .then_some(Some(effort));
        self.apply_turn_settings_locked(
            &turn.sub_id,
            TurnSettingsUpdate {
                effort,
                ..Default::default()
            },
            Some(&captured.target),
            Some(AutomaticEffort::SelfDirected(
                captured,
                &step.turn_cancellation,
            )),
        )
        .await
    }

    #[tracing::instrument(skip_all)]
    async fn apply_turn_settings_locked(
        &self,
        turn_id: &str,
        update: TurnSettingsUpdate,
        expected_turn_state: Option<&Weak<Mutex<TurnState>>>,
        automatic_effort: Option<AutomaticEffort<'_>>,
    ) -> TurnSettingsUpdateOutcome {
        let manual_model = automatic_effort.is_none() && update.model.is_some();
        let updates_system1_baseline = automatic_effort.is_none() && update.effort.is_some();
        let updates_model_settings = update.model.is_some()
            || update.effort.is_some()
            || update.summary.is_some()
            || update.service_tier.is_some();
        let requires_model_switching = updates_model_settings
            || (update.approvals_reviewer.is_none()
                && update.environments.is_none()
                && update.request_country.is_none());
        if requires_model_switching && !self.features.enabled(Feature::StepModelSwitching) {
            return TurnSettingsUpdateOutcome::Rejected {
                reason: "turn settings updates require the step_model_switching feature"
                    .to_string(),
            };
        }

        let Some(target) = self.live_turn_settings(turn_id).await else {
            return TurnSettingsUpdateOutcome::TargetUnavailable;
        };
        if expected_turn_state.is_some_and(|expected| !Weak::ptr_eq(&target.turn_state, expected)) {
            return TurnSettingsUpdateOutcome::TargetUnavailable;
        }
        let turn_context = &target.turn;
        let current = &target.current;
        if crate::external_runtime::is_native_model(&current.model_info.slug)
            && update.environments.is_some()
        {
            return TurnSettingsUpdateOutcome::Rejected {
                reason: "Native runtime environments cannot change during a turn".to_string(),
            };
        }
        if update.service_tier.is_some()
            && let Some(reason) = crate::agent::host::service_tier_override_rejection(self)
        {
            return TurnSettingsUpdateOutcome::Rejected {
                reason: reason.into(),
            };
        }
        if update
            .model
            .as_ref()
            .is_some_and(|model| *model != current.model_info.slug)
            && turn_context
                .extension_data
                .get::<crate::agent::helper_daybreak::SavedIntent>()
                .is_some()
        {
            return TurnSettingsUpdateOutcome::Rejected {
                reason: "Change the model on the next turn when using a saved Daybreak choice"
                    .to_string(),
            };
        }
        let TurnSettingsUpdate {
            request_country,
            approvals_reviewer,
            environments: environment_requests,
            model,
            effort,
            summary,
            service_tier,
        } = update;
        let environments = environment_requests.map(|requests| {
            TurnEnvironmentSelection::select_all(requests, &self.services.selected_capability_roots)
        });
        let updates_step_settings =
            updates_model_settings || approvals_reviewer.is_some() || request_country.is_some();
        let update = StepSettingsUpdate {
            request_country,
            approvals_reviewer,
            model,
            effort,
            reasoning_summary: summary,
            service_tier,
            ..Default::default()
        };
        // Build the proposed model and reviewer settings.
        // Apply only the fields the caller supplied to the settings captured above. The task can
        // progress, finish, or be cancelled while this awaits; we don't hold the update locks here.
        let prepared = if updates_step_settings {
            let current_environments = self.services.turn_environments.selections();
            let proposed = environments.as_deref().unwrap_or(&current_environments);
            self.prepare_step_settings_activation(turn_context, current, &update, proposed)
                .await
                .map(Some)
        } else {
            Ok(None)
        };

        // Validate the environment configuration supplied in the update.
        let environment_config_validation = environments.as_deref().map(|environments| {
            validate_environment_configs(
                environments,
                &self.features,
                turn_context.config.spawn_environment_ids.as_deref(),
            )
        });

        // Confirm the task we originally targeted is still running.
        let (active, state) = self.lock_active_with(&self.state).await;
        let Some(task) = active.as_ref().and_then(|active| target.task(active)) else {
            return TurnSettingsUpdateOutcome::TargetUnavailable;
        };
        // Client submissions are serialized, but a confirmed tool call can
        // publish while another update is resolving its model outside the lock.
        if !Arc::ptr_eq(current, &task.turn_context.next_step_settings.load()) {
            return TurnSettingsUpdateOutcome::Rejected {
                reason: "Turn settings changed concurrently. Retry the update.".into(),
            };
        }
        let updated_settings = match prepared {
            Ok(settings) => settings,
            Err(reason) => return TurnSettingsUpdateOutcome::Rejected { reason },
        };
        let candidate_settings = updated_settings.as_ref().unwrap_or(current.as_ref());

        // Recheck the latest rules before applying the update.
        // Managed requirements can change during model lookup. Keep the live authorization and
        // safety checks together with applying the update under state and active_turn; no model
        // lookup or other preparation runs under these locks.
        if automatic_effort.as_ref().is_some_and(|automatic| {
            self.shutting_down.is_cancelled()
                || match automatic {
                    AutomaticEffort::External(guard) => {
                        guard.freshness.is_cancelled()
                            || tokio::time::Instant::now() >= guard.deadline
                    }
                    AutomaticEffort::SelfDirected(captured, cancellation) => {
                        !captured.revision.matches(self, turn_context)
                            || cancellation.is_cancelled()
                            || !Arc::ptr_eq(current, &captured.expected)
                    }
                }
        }) {
            return TurnSettingsUpdateOutcome::TargetUnavailable;
        }
        // A later retained step can reuse the same settings. Keep its identity
        // stable through publication so a cell from an earlier step cannot adjust it.
        let _retained_step =
            if let Some(AutomaticEffort::SelfDirected(captured, _)) = &automatic_effort {
                let Some(turn_state) = active
                    .as_ref()
                    .and_then(|active| active.turn_state.try_lock().ok())
                else {
                    return TurnSettingsUpdateOutcome::TargetUnavailable;
                };
                if !turn_state
                    .last_known_step_context
                    .as_ref()
                    .and_then(|step| step.extension_data.get::<SelfReasoningStep>())
                    .is_some_and(|latest| Arc::ptr_eq(captured, &latest))
                {
                    return TurnSettingsUpdateOutcome::TargetUnavailable;
                }
                Some(turn_state)
            } else {
                None
            };
        // Environment configuration can arrive before its executor connects. If this update
        // omits environments, use what the running turn's manager knows now.
        let current_environments = self.services.turn_environments.selections();
        let proposed = environments.as_deref().unwrap_or(&current_environments);
        let validation = (|| {
            if let Some(configs) = environment_config_validation {
                validate_environment_ids_and_cwds(
                    &self.services.turn_environments.environment_manager(),
                    proposed
                        .iter()
                        .map(|selection| (selection.environment_id.as_str(), &selection.cwd)),
                )
                .map_err(|error| error.to_string())?;
                ensure_configs_stay_owner_provided(&current_environments, proposed)
                    .map_err(|error| error.to_string())?;
                configs.map_err(|error| error.to_string())?;
            }
            self.validate_active_step_settings(
                turn_context,
                candidate_settings,
                &state.session_configuration,
                proposed,
            )
            .map_err(|error| error.to_string())?;
            // Neither a reviewer nor an environment change changes model-owned authority.
            if requires_model_switching {
                check_legacy_turn_safety(
                    turn_context,
                    current,
                    candidate_settings,
                    &state.session_configuration.original_config_do_not_use,
                )?;
            }
            Ok::<_, String>(())
        })();
        if let Err(reason) = validation {
            return TurnSettingsUpdateOutcome::Rejected { reason };
        }

        // Save changed settings first. The manager then installs any new environment list before
        // waking waiting work. The next step cannot read either until we release this lock.
        if let Some(settings) = updated_settings {
            if manual_model || updates_system1_baseline {
                task.turn_context.reset_system1_stability();
                self.invalidate_system1();
            }
            if updates_system1_baseline {
                task.turn_context
                    .extension_data
                    .insert(super::system1::System1Baseline(
                        settings.reasoning_effort().cloned(),
                    ));
            }
            if settings.model_info.slug
                != task.turn_context.next_step_settings.load().model_info.slug
                && let Some(source) = self
                    .services
                    .thread_extension_data
                    .get::<super::turn_context::PredictionSource>()
            {
                source.invalidate_for_model_switch(&task.turn_context.sub_id);
            }
            let settings = Arc::new(settings);
            let settings = match automatic_effort {
                Some(AutomaticEffort::External(_)) => {
                    self.request_step_settings(settings, turn_context, &state)
                }
                Some(AutomaticEffort::SelfDirected(captured, _)) => {
                    turn_context
                        .extension_data
                        .insert(SelfReasoningOverride(Arc::clone(captured)));
                    settings
                }
                None => settings,
            };
            task.turn_context.next_step_settings.store(settings);
        }
        if environments.is_some() {
            self.services.turn_environments.update_selections(proposed);
        }
        TurnSettingsUpdateOutcome::Applied
    }

    async fn prepare_step_settings_activation(
        &self,
        turn_context: &TurnContext,
        current: &ResolvedStepSettings,
        update: &StepSettingsUpdate,
        environments: &[TurnEnvironmentSelection],
    ) -> Result<ResolvedStepSettings, String> {
        let (config, overrides, trusted_guardian_reviewer) = {
            let state = self.state.lock().await;
            let configuration = &state.session_configuration;
            (
                Arc::clone(&configuration.original_config_do_not_use),
                configuration.model_info_overrides.clone(),
                configuration.trusted_guardian_reviewer,
            )
        };
        let constraints = StepSettingsConstraints {
            requirements: config.config_layer_stack.requirements(),
            external_models: &config.external_models,
            model_provider_id: &config.model_provider_id,
            guardian_approval_enabled: self.features.enabled(Feature::GuardianApproval),
            trusted_guardian_reviewer,
            has_full_disk_write_access: any_environment_has_full_disk_write(
                turn_context,
                environments,
            ),
        };
        let settings = current
            .apply_update(
                update,
                &constraints,
                self.services.inference().catalog.as_ref(),
                &overrides,
                &self.features,
            )
            .await
            .map_err(|error| error.to_string())?;
        // Changes to the selected model or reviewer must also satisfy the
        // policy that continues to apply to this turn's MCP actions.
        if update.approvals_reviewer.is_some() || update.model.is_some() {
            let requirements = turn_context.config.config_layer_stack.requirements();
            requirements
                .approvals_reviewer
                .can_set(&settings.approvals_reviewer())
                .and_then(|()| {
                    settings.selected().validate(&StepSettingsConstraints {
                        requirements,
                        ..constraints
                    })
                })
                .map_err(|error| error.to_string())?;
        }
        Ok(settings)
    }

    /// Rechecks ordinary managed authorization after asynchronous resolution.
    /// Unlike the temporary legacy-turn check, these requirements also apply
    /// once all execution consumers read their captured `StepContext`.
    pub(super) fn validate_active_step_settings(
        &self,
        turn_context: &TurnContext,
        settings: &ResolvedStepSettings,
        configuration: &SessionConfiguration,
        environments: &[TurnEnvironmentSelection],
    ) -> ConstraintResult<()> {
        let requirements = configuration
            .original_config_do_not_use
            .config_layer_stack
            .requirements();
        settings.revalidate(&StepSettingsConstraints {
            requirements,
            external_models: &configuration.original_config_do_not_use.external_models,
            model_provider_id: &configuration.original_config_do_not_use.model_provider_id,
            guardian_approval_enabled: self.features.enabled(Feature::GuardianApproval),
            trusted_guardian_reviewer: configuration.trusted_guardian_reviewer,
            has_full_disk_write_access: any_environment_has_full_disk_write(
                turn_context,
                environments,
            ),
        })
    }
}

fn any_environment_has_full_disk_write(
    turn: &TurnContext,
    environments: &[TurnEnvironmentSelection],
) -> bool {
    let fallback = turn.config.permissions.permission_profile();
    let mut known = environments
        .iter()
        .filter_map(|environment| environment_has_full_disk_write(environment, fallback));
    match known.next() {
        Some(first) => first || known.any(|full_write| full_write),
        None => fallback
            .file_system_sandbox_policy()
            .has_full_disk_write_access(),
    }
}

#[cfg(test)]
#[path = "step_activation_tests.rs"]
mod tests;
