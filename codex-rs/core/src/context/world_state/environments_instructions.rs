use super::PreviousSectionState;
use super::SectionTransition;
use super::WorldStateSection;
use super::WorldStateUpdate;
use crate::context::ContextualUserFragment;
use crate::context::EnvironmentsInstructions;
use crate::environment_selection::EnvironmentStatusMode;

/// Execution-environment guidance for the tools exposed in this step.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct EnvironmentsInstructionsState {
    enabled: bool,
    status_mode: EnvironmentStatusMode,
    wait_available: bool,
}

impl EnvironmentsInstructionsState {
    pub(crate) fn new(
        enabled: bool,
        status_mode: EnvironmentStatusMode,
        wait_available: bool,
    ) -> Self {
        Self {
            enabled,
            status_mode,
            wait_available,
        }
    }
}

impl WorldStateSection for EnvironmentsInstructionsState {
    const ID: &'static str = "environments_instructions";
    type Snapshot = bool;
    const NEEDS_LATEST_FRAGMENT: bool = true;

    fn matches_legacy_fragment(role: &str, text: &str) -> bool {
        role == "developer" && EnvironmentsInstructions::matches_text(text)
    }

    fn has_retained_fragment_matcher() -> bool {
        true
    }

    fn matches_retained_fragment(role: &str, text: &str) -> bool {
        Self::matches_legacy_fragment(role, text)
    }

    fn render_retained_diff(
        &self,
        previous: PreviousSectionState<'_, Self::Snapshot>,
        retained: Option<&str>,
    ) -> SectionTransition<Self::Snapshot> {
        // Older checkpoints record only the enabled bit, not which guidance was sent.
        if self.enabled
            && let Some(text) = retained
        {
            let guidance = EnvironmentsInstructions {
                status_mode: self.status_mode,
                wait_available: self.wait_available,
            };
            if let codex_protocol::models::ContentItem::InputText { text: current } =
                guidance.render()
                && text != current
            {
                return (Some(true), vec![WorldStateUpdate::fragment(guidance)]);
            }
        }
        self.render_diff(previous)
    }

    fn render_diff(
        &self,
        previous: PreviousSectionState<'_, Self::Snapshot>,
    ) -> SectionTransition<Self::Snapshot> {
        let current = self.enabled;
        if !self.enabled
            || matches!(previous, PreviousSectionState::Known(previous) if *previous)
            || matches!(previous, PreviousSectionState::Unknown)
        {
            return (Some(current), Vec::new());
        }

        (
            Some(current),
            vec![WorldStateUpdate::fragment(EnvironmentsInstructions {
                status_mode: self.status_mode,
                wait_available: self.wait_available,
            })],
        )
    }
}

#[cfg(test)]
#[path = "environments_instructions_tests.rs"]
mod tests;
