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
use crate::state::SessionState;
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
    pub(super) fn request_for(&self, model: &str) -> Option<&Arc<RequestEffort>> {
        match self {
            Self::Request(pin) if pin.model == model => Some(pin),
            Self::Unset | Self::UseFirstRequest | Self::Active { .. } | Self::Request(_) => None,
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
        if !self.request_supports_updates(settings) {
            if let Some(pin) = &settings.request_effort {
                self.state.lock().await.reasoning_effort_pin =
                    ReasoningEffortPin::Request(Arc::clone(pin));
                if let Some(effort) = settings.reasoning_effort() {
                    self.record_applied_effort(step_context, effort).await;
                }
            }
            return;
        }
        let Some(effort) = Self::effort_for_configuration_update(settings) else {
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
        if let Some(pin) = state.reasoning_effort_pin.request_for(&model.slug)
            && pin.effort_revision == state.effort_revision
        {
            if let Some(effort) = &pin.effort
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
            if pin.effort.as_ref() == settings.reasoning_effort()
                && pin.baseline.as_ref() == baseline
            {
                Arc::make_mut(&mut settings).request_effort = Some(Arc::clone(pin));
                return settings;
            }
        }
        let pin = RequestEffort {
            effort_revision: state.effort_revision,
            model: settings.model_info.slug.clone(),
            baseline: baseline.cloned(),
            effort: settings.reasoning_effort().cloned(),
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
            if usage == RequestEffortUsage::Compaction {
                // Omission is itself a cached setting, not a missing pin.
                return pin
                    .filter(|pin| {
                        pin.effort.as_ref().is_none_or(|level| {
                            model
                                .supported_reasoning_levels
                                .iter()
                                .any(|p| &p.effort == level)
                        })
                    })
                    .map_or(selected_effort, |pin| pin.effort.clone());
            }
            // An explicit prewarm can establish the baseline before any turn.
            if pin.is_none_or(|pin| pin.effort != selected_effort) {
                state.reasoning_effort_pin = ReasoningEffortPin::Request(Arc::new(RequestEffort {
                    effort_revision: state.effort_revision,
                    model: model.slug.clone(),
                    baseline: selected_effort.clone(),
                    effort: selected_effort.clone(),
                }));
            }
            return selected_effort;
        }
        let effort = Self::effort_for_configuration_update(settings);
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
