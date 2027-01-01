//! An exec directive replaces one selector call without changing its stored selection.
use super::ORDINARY_EFFORTS;
use super::ReasoningEffort;
use super::Session;
use super::SessionConfiguration;
use super::TurnContext;
use super::allowed_efforts;
use super::ordinary_agent_session;
use crate::session::step_settings::ResolvedStepSettings;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::PoisonError;

/// Shared by the turn and its captured steps. Manual changes detach the slot so
/// an in-flight response can only write to its obsolete copy.
pub(crate) struct EffortDirective {
    pub(crate) choices: Vec<ReasoningEffort>,
    pub(in crate::session) revision: u64,
    pending: Mutex<Option<ReasoningEffort>>,
}

impl EffortDirective {
    pub(crate) fn request(&self, effort: ReasoningEffort) {
        *self.pending.lock().unwrap_or_else(PoisonError::into_inner) = Some(effort);
    }

    pub(in crate::session) fn pending(&self, revision: u64) -> Option<ReasoningEffort> {
        if self.revision != revision {
            return None;
        }
        self.pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub(super) fn clear(&self) {
        self.pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
    }
}

impl Session {
    pub(in crate::session) fn effort_directive(
        &self,
        settings: &ResolvedStepSettings,
        configuration: &SessionConfiguration,
        turn: &TurnContext,
    ) -> Option<Arc<EffortDirective>> {
        let config = &turn.config.system1;
        let model = &settings.model_info;
        let mode = self.system1_state(config.enabled, /*initial_revision*/ 0);
        if !mode.enabled
            || !self.system1_model_supported(config, model)
            || crate::external_runtime::is_native_model(&model.slug)
            || !self.request_supports_updates(settings)
            || !ordinary_agent_session(&turn.session_source, configuration.thread_source.as_ref())
            || settings
                .effective_reasoning_effort()
                .is_none_or(|effort| !ORDINARY_EFFORTS.contains(&effort))
        {
            return None;
        }
        if let Some(slot) = turn.extension_data.get::<EffortDirective>()
            && slot.revision == mode.revision
        {
            return Some(slot);
        }
        let choices: Vec<_> = allowed_efforts(config, model, &turn.session_source)
            .filter(|level| **level != ReasoningEffort::Max)
            .cloned()
            .collect();
        if choices.len() < 2 {
            return None;
        }
        let slot = Arc::new(EffortDirective {
            choices,
            revision: mode.revision,
            pending: Mutex::default(),
        });
        turn.extension_data.insert_arc(Arc::clone(&slot));
        Some(slot)
    }
}
