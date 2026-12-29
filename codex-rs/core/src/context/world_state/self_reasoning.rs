//! Tells a self-directed System1 model its baseline and current effort.
//! Append-only: tool descriptions stay fixed, so a change keeps the cached prefix.

use super::PreviousSectionState;
use super::SectionTransition;
use super::WorldStateHash;
use super::WorldStateSection;
use super::WorldStateUpdate;
use crate::context::ContextualUserFragment;
use codex_protocol::models::ContentItem;
use codex_protocol::models::ContentItemKind;
use codex_protocol::models::input_text;

#[derive(Clone, Debug)]
pub(crate) struct SelfReasoningState {
    pub(crate) baseline: String,
    pub(crate) last: String,
}

impl ContextualUserFragment for SelfReasoningState {
    fn content_kind(&self) -> ContentItemKind {
        ContentItemKind("system1.self_reasoning".to_string())
    }

    fn role(&self) -> &'static str {
        "developer"
    }

    fn markers(&self) -> (&'static str, &'static str) {
        Self::type_markers()
    }

    fn type_markers() -> (&'static str, &'static str) {
        ("<reasoning_effort>", "</reasoning_effort>")
    }

    fn body(&self) -> ContentItem {
        let Self { baseline, last } = self;
        input_text(format!(
            "\ntask_baseline_effort: {baseline}\nlast_effort: {last}\n"
        ))
    }
}

impl WorldStateSection for SelfReasoningState {
    const ID: &'static str = "self_reasoning";
    type Snapshot = WorldStateHash;

    fn matches_legacy_fragment(role: &str, text: &str) -> bool {
        role == "developer" && Self::matches_text(text)
    }

    fn has_retained_fragment_matcher() -> bool {
        true
    }

    fn matches_retained_fragment(role: &str, text: &str) -> bool {
        Self::matches_legacy_fragment(role, text)
    }

    fn render_diff(
        &self,
        previous: PreviousSectionState<'_, Self::Snapshot>,
    ) -> SectionTransition<Self::Snapshot> {
        let current = WorldStateHash::from_fragment(self);
        if matches!(previous, PreviousSectionState::Known(previous) if previous == &current) {
            return (None, Vec::new());
        }
        (
            Some(current),
            vec![WorldStateUpdate::fragment(self.clone())],
        )
    }
}
