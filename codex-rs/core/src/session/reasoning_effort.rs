//! Request effort follows successful samples, never speculative or failed requests.
//! A model's first successful request establishes the prefix. Subsequent changes
//! are trusted, append-only updates. Request-only routes instead record each
//! change of prefix, including explicit omission of effort.

use super::session::Session;
use super::step_context::StepContext;
use super::step_settings::ResolvedStepSettings;
use super::system1::System1Baseline;
use super::thread_settings;
use super::turn_context::AppliedEffort;
use super::turn_context::TurnContext;
use crate::state::SessionState;
use codex_history::CodexHarnessMetadata;
use codex_history::RequestEffort;
use codex_history::RequestOnlyEffort;
use codex_history::ResponseItemEnvelope;
use codex_history::RolloutEventMetadata;
use codex_history::RolloutItem;
use codex_protocol::models::ConfigurationReasoning;
use codex_protocol::models::ResponseItem;
use codex_protocol::openai_models::ModelOrigin;
use codex_protocol::openai_models::ReasoningEffort;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::RawResponseCompletedEvent;
use std::sync::Arc;

/// Request-only routes compact with the old prefix, not a pending manual edit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RequestEffortUsage {
    Sampling,
    Compaction,
}

impl SessionState {
    pub(super) fn completed_effort(&self, model: &str) -> Option<&Arc<RequestEffort>> {
        self.completed_efforts
            .iter()
            .find(|request| request.model == model)
    }

    fn remember_effort(&mut self, request: Arc<RequestEffort>) {
        self.completed_efforts
            .retain(|prior| prior.model != request.model);
        self.completed_efforts.push(request);
    }

    pub(super) fn restore_completed_efforts(
        &mut self,
        turn: &TurnContext,
        requests: Vec<Arc<RequestEffort>>,
    ) {
        self.completed_efforts.clear();
        let api = turn.provider.info().wire_api.to_string();
        for request in requests {
            if request.provider == turn.config.model_provider_id && request.api == api {
                // An edit before the first prompt need not have materialized a rollout.
                if let Some(choice) = &request.request_only {
                    self.effort_revision = self.effort_revision.max(choice.effort_revision);
                }
                self.remember_effort(request);
            }
        }
    }

    fn prefix_effort(&self, settings: &ResolvedStepSettings) -> Option<ReasoningEffort> {
        let model = &settings.model_info;
        let effort = self.completed_effort(&model.slug)?.effort.clone()?;
        // A catalog refresh can invalidate the prefix. Only a successful replacement retires it.
        (model.origin != ModelOrigin::Provider
            || model.supported_reasoning_levels.is_empty()
            || model
                .supported_reasoning_levels
                .iter()
                .any(|preset| model.resolve_reasoning_effort(preset.effort.clone()) == effort))
        .then_some(effort)
    }
}

impl Session {
    pub(super) fn request_supports_updates(&self, settings: &ResolvedStepSettings) -> bool {
        self.services
            .inference()
            .client
            .reasoning_effort_override_enabled(&settings.model_info)
    }

    /// Persist only changes of request prefix. Streamed output items can precede
    /// failure; token usage may be absent on success or present on interruption.
    pub(super) async fn record_completed_effort(
        &self,
        turn: &TurnContext,
        settings: &ResolvedStepSettings,
        effort: Option<ReasoningEffort>,
        response_id: &str,
    ) {
        let model = &settings.model_info;
        let request_only = &settings.request_effort;
        if request_only.is_none()
            && (!self.request_supports_updates(settings)
                || Self::effort_for_configuration_update(settings).is_none())
        {
            return;
        }
        let effort = effort
            .or_else(|| model.default_reasoning_level.clone())
            .map(|level| model.resolve_reasoning_effort(level));
        if self
            .state
            .lock()
            .await
            .completed_effort(&model.slug)
            .is_some_and(|prior| prior.effort == effort && &prior.request_only == request_only)
        {
            return;
        }
        let request = Arc::new(RequestEffort {
            provider: turn.config.model_provider_id.clone(),
            api: turn.provider.info().wire_api.to_string(),
            model: model.slug.clone(),
            effort,
            request_only: request_only.clone(),
        });
        // Forkable prefix evidence is independent of the parent's usage accounting.
        if self
            .persist_rollout_items(&[RolloutItem::EventMsg {
                event: EventMsg::RawResponseCompleted(RawResponseCompletedEvent {
                    response_id: response_id.to_owned(),
                    guardian: None,
                    token_usage: None,
                    usage_metadata: None,
                }),
                metadata: Some(RolloutEventMetadata {
                    request_effort: Some(Arc::clone(&request)),
                    ..Default::default()
                }),
            }])
            .await
        {
            self.state.lock().await.remember_effort(request);
        }
    }

    /// Establishes the selected effort in surviving history, independent of replayed settings.
    pub(crate) async fn record_reasoning_effort_override(&self, step_context: &StepContext) {
        let settings = &step_context.settings;
        if !self.request_supports_updates(settings) {
            if settings.request_effort.is_some()
                && let Some(effort) = settings.reasoning_effort()
            {
                self.record_applied_effort(step_context, effort).await;
            }
            return;
        }
        let Some(effort) = Self::effort_for_configuration_update(settings) else {
            return;
        };
        self.record_applied_effort(step_context, &effort).await;
        let should_skip = {
            let state = self.state.lock().await;
            let latest = state
                .history
                .annotated_items()
                .iter()
                .rev()
                .find_map(|envelope| {
                    if let ResponseItem::ConfigurationUpdate { reasoning } = envelope.item.as_ref()
                        && envelope.metadata.as_ref()?.harness_authored_configuration
                    {
                        Some(&reasoning.effort)
                    } else {
                        None
                    }
                });
            // Inherited updates still apply to this request, even on a new model.
            latest
                .cloned()
                .or_else(|| state.prefix_effort(settings))
                .is_none_or(|current| current == effort)
        };
        if should_skip {
            return;
        }

        self.record_annotated_conversation_items(
            step_context.turn.as_ref(),
            &step_context.settings.model_info,
            vec![ResponseItemEnvelope {
                item: ResponseItem::ConfigurationUpdate {
                    reasoning: ConfigurationReasoning { effort },
                }
                .into(),
                metadata: Some(CodexHarnessMetadata {
                    harness_authored_configuration: true,
                    ..Default::default()
                }),
            }],
        )
        .await;
    }

    /// Capture the manual revision with the step, not when its output arrives.
    /// A later edit invalidates reuse on both warm and cold turns, not compaction.
    pub(super) fn request_step_settings(
        &self,
        mut settings: Arc<ResolvedStepSettings>,
        turn: &TurnContext,
        state: &SessionState,
    ) -> Arc<ResolvedStepSettings> {
        let model = &settings.model_info;
        if settings.request_effort.is_some()
            || model.supported_reasoning_levels.len() < 2
            || crate::external_runtime::is_native_model(&model.slug)
            || self.request_supports_updates(&settings)
            || state
                .session_configuration
                .system1_provider_block_reason()
                .is_some()
        {
            return settings;
        }
        let manual = turn.extension_data.get::<System1Baseline>();
        let baseline = manual
            .as_ref()
            .map_or_else(|| turn.reasoning_effort(), |value| value.0.as_ref());
        if let Some(pin) = state
            .completed_effort(&model.slug)
            .and_then(|request| request.request_only.as_ref())
            && pin.effort_revision == state.effort_revision
        {
            if let Some(effort) = &pin.selected
                && settings.reasoning_effort() == pin.baseline.as_ref()
                && settings.effective_reasoning_effort().as_ref() != Some(effort)
                && manual.is_none()
                && self.system1_enabled(turn.config.system1.enabled)
                && super::system1::allowed_efforts(
                    &turn.config.system1,
                    model,
                    &turn.session_source,
                )
                .any(|level| level == effort)
            {
                settings = Arc::new(settings.with_effort(effort));
            }
            if pin.selected.as_ref() == settings.reasoning_effort()
                && pin.baseline.as_ref() == baseline
            {
                Arc::make_mut(&mut settings).request_effort = Some(Arc::clone(pin));
                return settings;
            }
        }
        let pin = RequestOnlyEffort {
            effort_revision: state.effort_revision,
            baseline: baseline.cloned(),
            selected: settings.reasoning_effort().cloned(),
        };
        Arc::make_mut(&mut settings).request_effort = Some(Arc::new(pin));
        settings
    }

    /// An update is omitted when the first request of a window already carries the effort,
    /// so the turn record must state it. The saved settings follow to keep resume unchanged.
    pub(crate) async fn record_applied_effort(
        &self,
        step_context: &StepContext,
        effort: &ReasoningEffort,
    ) {
        if self
            .state
            .lock()
            .await
            .history
            .reference_context_item_ref()
            .is_none_or(|item| item.effort.as_ref() == Some(effort))
        {
            return;
        }
        step_context
            .turn
            .extension_data
            .insert(AppliedEffort(effort.clone()));
        let item = step_context.to_turn_context_item();
        let _settings_guard = thread_settings::acquire_persistence_lock(self).await;
        self.persist_rollout_items(&[
            RolloutItem::TurnContext(item.clone()),
            RolloutItem::EventMsg(thread_settings::applied_event(self).await),
        ])
        .await;
        self.state
            .lock()
            .await
            .set_reference_context_item(Some(item));
    }

    /// Sampling and compaction share the original request effort for this context window.
    pub(crate) async fn reasoning_effort_for_request(
        &self,
        settings: &ResolvedStepSettings,
        usage: RequestEffortUsage,
    ) -> Option<ReasoningEffort> {
        let selected = settings.reasoning_effort().cloned();
        if self.request_supports_updates(settings) {
            let desired = Self::effort_for_configuration_update(settings);
            if desired.is_none() && usage == RequestEffortUsage::Sampling {
                return selected;
            }
            return self
                .state
                .lock()
                .await
                .prefix_effort(settings)
                .or(desired)
                .or(selected);
        }
        if usage == RequestEffortUsage::Compaction {
            let state = self.state.lock().await;
            let model = &settings.model_info;
            if state
                .session_configuration
                .system1_provider_block_reason()
                .is_none()
                && let Some(request) = state.completed_effort(&model.slug)
                && request.request_only.is_some()
                && request.effort.as_ref().is_none_or(|level| {
                    model
                        .supported_reasoning_levels
                        .iter()
                        .any(|p| model.resolve_reasoning_effort(p.effort.clone()) == *level)
                })
            {
                return request.effort.clone();
            }
        }
        selected
    }

    fn effort_for_configuration_update(settings: &ResolvedStepSettings) -> Option<ReasoningEffort> {
        let effort = settings
            .model_info
            .resolve_reasoning_effort(settings.effective_reasoning_effort()?);
        // Persistent normalizes to "disabled". Keep unknown custom values out of
        // durable updates so injected items stay bounded to known backend modes.
        if matches!(&effort, ReasoningEffort::Custom(value) if value != "disabled") {
            return None;
        }
        Some(effort)
    }
}

#[cfg(test)]
#[path = "reasoning_effort_tests.rs"]
mod tests;
