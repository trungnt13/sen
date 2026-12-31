//! The executing model can hold a temporary minimum effort alongside the selector.
//! Selection and minimum stay separate, so a release returns to the selector's choice.

use super::super::session::Session;
use super::super::session::SessionConfiguration;
use super::super::step_context::StepContext;
use super::super::step_settings::ResolvedStepSettings;
use super::super::turn_context::TurnContext;
use super::ORDINARY_EFFORTS;
use super::System1Baseline;
use super::allowed_efforts;
use super::ordinary_agent_session;
use codex_protocol::openai_models::ReasoningEffort;
use std::sync::Arc;

struct EffortMinimum(ReasoningEffort);

/// Levels offered for this step, lowest first. The lowest releases the minimum.
pub(crate) struct EffortChoices(pub(crate) Vec<ReasoningEffort>);

impl TurnContext {
    /// A manual choice supersedes the model's minimum.
    pub(in crate::session) fn set_system1_baseline(&self, effort: Option<ReasoningEffort>) {
        self.extension_data.remove::<EffortMinimum>();
        self.extension_data.insert(System1Baseline(effort));
    }
}

impl Session {
    pub(in crate::session) fn effort_choices(
        &self,
        settings: &ResolvedStepSettings,
        configuration: &SessionConfiguration,
        turn: &TurnContext,
    ) -> Option<EffortChoices> {
        let config = &turn.config.system1;
        let model = &settings.model_info;
        if !self.system1_enabled(config.enabled)
            || !self.system1_features_enabled()
            || crate::external_runtime::is_native_model(&model.slug)
            || !self.request_supports_updates(settings)
            || !ordinary_agent_session(&turn.session_source, configuration.thread_source.as_ref())
            || settings
                .effective_reasoning_effort()
                .is_none_or(|effort| !ORDINARY_EFFORTS.contains(&effort))
        {
            return None;
        }
        let choices: Vec<_> = allowed_efforts(config, model, &turn.session_source)
            .filter(|effort| **effort != ReasoningEffort::Max)
            .cloned()
            .collect();
        (choices.len() > 1).then_some(EffortChoices(choices))
    }

    /// Raises only the captured step. The stored selection must stay unraised.
    pub(in crate::session) fn raise_to_minimum(
        &self,
        settings: Arc<ResolvedStepSettings>,
        turn: &TurnContext,
    ) -> Arc<ResolvedStepSettings> {
        let Some(minimum) = turn.extension_data.get::<EffortMinimum>() else {
            return settings;
        };
        let config = &turn.config.system1;
        let rank =
            |effort: &ReasoningEffort| ORDINARY_EFFORTS.iter().position(|level| level == effort);
        let raises = settings
            .effective_reasoning_effort()
            .and_then(|effort| rank(&effort))
            .is_some_and(|current| rank(&minimum.0) > Some(current));
        if raises
            && self.system1_enabled(config.enabled)
            && self.request_supports_updates(&settings)
            && allowed_efforts(config, &settings.model_info, &turn.session_source)
                .any(|effort| *effort == minimum.0)
        {
            Arc::new(settings.with_effort(&minimum.0))
        } else {
            settings
        }
    }

    /// Returns the next response's effort before any new selector decision.
    pub(crate) fn set_effort_minimum(
        &self,
        step: &StepContext,
        effort: ReasoningEffort,
    ) -> Option<ReasoningEffort> {
        let choices = step.extension_data.get::<EffortChoices>()?;
        if !choices.0.contains(&effort) {
            return None;
        }
        let turn = &step.turn;
        if choices.0.first() == Some(&effort) {
            turn.extension_data.remove::<EffortMinimum>();
        } else {
            turn.extension_data.insert(EffortMinimum(effort));
        }
        turn.reset_system1_stability();
        self.raise_to_minimum(turn.next_step_settings.load_full(), turn)
            .effective_reasoning_effort()
    }
}
