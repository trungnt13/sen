//! Cache-preserving effort updates and the request-effort baseline for a context window.
//!
//! Only trusted harness items establish overrides. Replay preserves startup prewarm's
//! baseline while it is retained.
//! Successful compaction retires the overrides and allows a fresh request baseline.
//! Fixed-effort workers always use their selected request-level effort.
//! Unsupported models use selected request effort without rewriting saved updates.
//! A provider catalog can retire a request pin that is invalid for a new step.

use super::session::Session;
use super::step_context::StepContext;
use super::step_settings::ResolvedStepSettings;
use super::system1::System1Baseline;
use super::thread_settings;
use super::turn_context::AppliedEffort;
use super::turn_context::TurnContext;
use crate::state::ReasoningEffortPin;
use codex_history::CodexHarnessMetadata;
use codex_history::RequestEffort;
use codex_history::ResponseItemEnvelope;
use codex_history::RolloutItem;
use codex_protocol::models::ConfigurationReasoning;
use codex_protocol::models::ResponseItem;
use codex_protocol::openai_models::ModelOrigin;
use codex_protocol::openai_models::ReasoningEffort;
use std::sync::Arc;

/// Sampling can establish a pin; compaction must not change live state before it succeeds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RequestEffortUsage {
    Sampling,
    Compaction,
}

impl ReasoningEffortPin {
    pub(super) fn request_for(&self, model: &str) -> Option<&RequestEffort> {
        match self {
            Self::Request(pin) if pin.model == model => Some(pin),
            Self::Unset | Self::UseFirstRequest | Self::Active { .. } | Self::Request(_) => None,
        }
    }

    /// Keep the sampled effort for compaction, but stop applying it to future prompts.
    pub(super) fn manual_effort_selected(&mut self) {
        if let Self::Request(pin) = self {
            Arc::make_mut(pin).baseline = pin.effort.clone();
        }
    }
}

impl Session {
    pub(super) fn request_supports_updates(&self, settings: &ResolvedStepSettings) -> bool {
        self.services
            .inference()
            .client
            .reasoning_effort_override_enabled(&settings.model_info)
    }

    /// Only an established baseline can be shared.
    pub(crate) async fn active_reasoning_effort_pin(&self) -> Option<ReasoningEffortPin> {
        let state = self.state.lock().await;
        match &state.reasoning_effort_pin {
            pin @ (ReasoningEffortPin::Active { .. } | ReasoningEffortPin::Request(_)) => {
                Some(pin.clone())
            }
            ReasoningEffortPin::Unset | ReasoningEffortPin::UseFirstRequest => None,
        }
    }

    /// Establishes the selected effort in surviving history, independent of replayed settings.
    pub(crate) async fn record_reasoning_effort_override(&self, step_context: &StepContext) {
        let settings = &step_context.settings;
        let Some(effort) = self.effort_for_configuration_update(settings) else {
            if !self.request_supports_updates(settings)
                && settings.model_info.supported_reasoning_levels.len() >= 2
            {
                let mut state = self.state.lock().await;
                if state
                    .session_configuration
                    .system1_provider_block_reason()
                    .is_some()
                {
                    return;
                }
                let turn = &step_context.turn;
                let pin = step_context.extension_data.get_or_init(|| RequestEffort {
                    model: settings.model_info.slug.clone(),
                    baseline: turn
                        .extension_data
                        .get::<System1Baseline>()
                        .map_or_else(|| turn.reasoning_effort().cloned(), |value| value.0.clone()),
                    effort: settings.reasoning_effort().cloned(),
                });
                state.reasoning_effort_pin = ReasoningEffortPin::Request(pin);
                drop(state);
                if let Some(effort) = settings.reasoning_effort() {
                    self.record_applied_effort(step_context, effort).await;
                }
            }
            return;
        };
        self.record_applied_effort(step_context, &effort).await;
        let should_skip = {
            let mut state = self.state.lock().await;
            if matches!(
                state.reasoning_effort_pin,
                ReasoningEffortPin::UseFirstRequest
            ) {
                // Compare against the effort the first request will send, unless a trusted
                // update in the inherited history already overrides it.
                state
                    .reasoning_effort_pin
                    .pin(&settings.model_info.slug, effort.clone());
            }
            let latest_override = state
                .history
                .annotated_items()
                .iter()
                .rev()
                .enumerate()
                .find_map(|(index, envelope)| {
                    if !envelope
                        .metadata
                        .as_ref()
                        .is_some_and(|metadata| metadata.harness_authored_configuration)
                    {
                        return None;
                    }
                    match envelope.item.as_ref() {
                        ResponseItem::ConfigurationUpdate { reasoning } => {
                            Some((index, &reasoning.effort))
                        }
                        _ => None,
                    }
                });
            // Recovery adds no user message. Reuse a matching trusted tail update even
            // before this runtime establishes its pin, rather than append adjacent updates.
            latest_override.is_some_and(|(index, established)| index == 0 && established == &effort)
                || state
                    .reasoning_effort_pin
                    .get(&settings.model_info.slug)
                    .is_some_and(|pinned| {
                        latest_override.map_or(&pinned, |(_, established)| established) == &effort
                    })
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

    /// Carry a request-only selection into the next turn without changing saved
    /// defaults. Explicit effort changes always win, including live overrides.
    pub(super) fn pinned_step_settings(
        &self,
        settings: Arc<ResolvedStepSettings>,
        turn: &TurnContext,
        pin: &ReasoningEffortPin,
    ) -> Arc<ResolvedStepSettings> {
        if let Some(pin) = pin.request_for(&settings.model_info.slug)
            && let Some(effort) = &pin.effort
            && settings.reasoning_effort() == pin.baseline.as_ref()
            && settings.effective_reasoning_effort().as_ref() != Some(effort)
            && turn.extension_data.get::<System1Baseline>().is_none()
            && self.system1_enabled(turn.config.system1.enabled)
            && !self.request_supports_updates(&settings)
            && super::system1::allowed_efforts(
                &turn.config.system1,
                &settings.model_info,
                &turn.session_source,
            )
            .any(|level| level == effort)
        {
            return Arc::new(settings.with_effort(effort));
        }
        settings
    }

    /// An update is omitted when the first request of a window already carries the effort,
    /// so the turn record must state it. The saved settings follow to keep resume unchanged.
    async fn record_applied_effort(&self, step_context: &StepContext, effort: &ReasoningEffort) {
        let recorded = self.reference_context_item().await;
        if recorded.is_none_or(|item| item.effort.as_ref() == Some(effort)) {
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
        let selected_effort = settings.reasoning_effort().cloned();
        if !self.request_supports_updates(settings) {
            let mut state = self.state.lock().await;
            if state
                .session_configuration
                .system1_provider_block_reason()
                .is_some()
            {
                return selected_effort;
            }
            let model = &settings.model_info;
            let pin = state.reasoning_effort_pin.request_for(&model.slug);
            match usage {
                RequestEffortUsage::Compaction => {
                    return pin
                        .and_then(|pin| pin.effort.clone())
                        .filter(|level| {
                            model
                                .supported_reasoning_levels
                                .iter()
                                .any(|p| p.effort == *level)
                        })
                        .or(selected_effort);
                }
                RequestEffortUsage::Sampling
                    if pin.is_none_or(|pin| pin.effort != selected_effort) =>
                {
                    // An explicit prewarm can establish the baseline before any turn.
                    state.reasoning_effort_pin =
                        ReasoningEffortPin::Request(Arc::new(RequestEffort {
                            model: model.slug.clone(),
                            baseline: selected_effort.clone(),
                            effort: selected_effort.clone(),
                        }));
                }
                RequestEffortUsage::Sampling => {}
            }
            return selected_effort;
        }
        let effort = self.effort_for_configuration_update(settings);
        let mut state = self.state.lock().await;
        if let Some(pinned) = state.reasoning_effort_pin.get(&settings.model_info.slug) {
            let model = &settings.model_info;
            let disallowed = model.origin == ModelOrigin::Provider
                && !model.supported_reasoning_levels.is_empty()
                && !model
                    .supported_reasoning_levels
                    .iter()
                    .any(|preset| model.resolve_reasoning_effort(preset.effort.clone()) == pinned);
            if disallowed {
                // Check the step's captured metadata, so a refresh cannot change a running
                // step. Failed compaction must not mutate the live request baseline.
                if usage == RequestEffortUsage::Sampling {
                    state.reasoning_effort_pin = ReasoningEffortPin::Unset;
                }
            } else if usage == RequestEffortUsage::Compaction {
                return Some(pinned);
            }
        }
        let Some(effort) = effort else {
            if usage == RequestEffortUsage::Sampling {
                state.reasoning_effort_pin = ReasoningEffortPin::Unset;
            }
            return selected_effort;
        };
        Some(match usage {
            RequestEffortUsage::Sampling => state
                .reasoning_effort_pin
                .pin(&settings.model_info.slug, effort),
            // Failed compaction and fallback-model lookups must not mutate the live pin.
            RequestEffortUsage::Compaction => effort,
        })
    }

    fn effort_for_configuration_update(
        &self,
        settings: &ResolvedStepSettings,
    ) -> Option<ReasoningEffort> {
        if !self.request_supports_updates(settings) {
            return None;
        }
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
