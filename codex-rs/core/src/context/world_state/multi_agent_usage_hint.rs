use super::PreviousSectionState;
use super::SectionTransition;
use super::WorldStateContextFragment;
use super::WorldStateHash;
use super::WorldStateSection;
use super::WorldStateUpdate;
use crate::context::ContextualUserFragment;
use crate::context::MultiAgentRoleInstructions;
use codex_extension_api::RenderedWorldStateFragment;
use codex_protocol::models::ContentItemKind;
use codex_protocol::models::ContentItemMetadata;
use codex_protocol::models::ContentItemNamespace;
use codex_protocol::models::input_text;

/// Configured or model-owned multi-agent instructions currently visible to the model.
#[derive(Clone, Debug)]
pub(crate) struct MultiAgentUsageHintState {
    instructions: MultiAgentRoleInstructions,
    fingerprint: WorldStateHash,
    namespace: Option<ContentItemNamespace>,
}

impl MultiAgentUsageHintState {
    pub(crate) fn new(instructions: MultiAgentRoleInstructions) -> Self {
        let fingerprint = WorldStateHash::from_fragment(&instructions);
        Self {
            instructions,
            fingerprint,
            namespace: None,
        }
    }

    pub(crate) fn with_namespace(mut self, namespace: ContentItemNamespace) -> Self {
        self.namespace = Some(namespace);
        self
    }
}

impl WorldStateSection for MultiAgentUsageHintState {
    const ID: &'static str = "multi_agent_usage_hint";
    type Snapshot = WorldStateHash;

    fn matches_current_legacy_fragment(&self, role: &str, text: &str) -> bool {
        role == self.instructions.role()
            && text == self.instructions.render().into_text().unwrap_or_default()
    }

    fn render_diff(
        &self,
        previous: PreviousSectionState<'_, Self::Snapshot>,
    ) -> SectionTransition<Self::Snapshot> {
        let fragment: Option<super::WorldStateFragment> = match previous {
            PreviousSectionState::Known(previous) if previous == &self.fingerprint => {
                return (None, Vec::new());
            }
            PreviousSectionState::Unknown => None,
            PreviousSectionState::Known(_) | PreviousSectionState::Absent => {
                Some(Box::new(self.instructions.clone().with_metadata(
                    ContentItemMetadata::tool(self.namespace.clone()),
                )))
            }
        };
        (
            Some(self.fingerprint.clone()),
            WorldStateUpdate::optional_standalone_boxed_fragment(fragment),
        )
    }
}

#[derive(Clone, Copy)]
pub(crate) struct MultiAgentGuidanceState {
    pub(crate) max_concurrency: usize,
    pub(crate) can_change_concurrency: bool,
}

impl MultiAgentGuidanceState {
    pub(crate) const MARKERS: (&'static str, &'static str) =
        ("<multi_agent_guidance>", "</multi_agent_guidance>");
    pub(crate) const KIND: &'static str = "multi_agent.guidance";
}

// Keep the existing numeric checkpoint for ordinary sessions.
#[derive(Clone, Copy, PartialEq, serde::Deserialize, serde::Serialize)]
#[serde(untagged)]
pub(crate) enum MultiAgentGuidanceSnapshot {
    Slots(usize),
    Configurable { slots: usize },
}

impl WorldStateSection for MultiAgentGuidanceState {
    const ID: &'static str = "multi_agent_guidance";
    type Snapshot = MultiAgentGuidanceSnapshot;

    fn matches_legacy_fragment(role: &str, text: &str) -> bool {
        role == "developer" && text.starts_with(Self::MARKERS.0)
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
        let Self {
            max_concurrency,
            can_change_concurrency,
        } = *self;
        let snapshot = if can_change_concurrency {
            MultiAgentGuidanceSnapshot::Configurable {
                slots: max_concurrency,
            }
        } else {
            MultiAgentGuidanceSnapshot::Slots(max_concurrency)
        };
        if matches!(previous, PreviousSectionState::Known(previous) if *previous == snapshot) {
            return (None, Vec::new());
        }
        let text = if max_concurrency > 1 || can_change_concurrency {
            let settings_hint = if can_change_concurrency {
                " This limit is configurable. If the task would benefit from more slots or the user requests them, consult the match-settings-to-the-task skill if available."
            } else if matches!(
                previous,
                PreviousSectionState::Known(MultiAgentGuidanceSnapshot::Configurable { .. })
            ) {
                " This limit can no longer be changed through the settings tools in this session."
            } else {
                ""
            };
            format!(
                "There are {max_concurrency} available concurrency slots, meaning that up to {max_concurrency} agents can be active at once, including you.{settings_hint}"
            )
        } else if matches!(
            previous,
            PreviousSectionState::Unknown
                | PreviousSectionState::Known(
                    MultiAgentGuidanceSnapshot::Slots(2..)
                        | MultiAgentGuidanceSnapshot::Configurable { .. }
                )
        ) {
            "The previously provided multi-agent concurrency guidance no longer applies.".to_owned()
        } else {
            return (None, Vec::new());
        };
        let fragment = WorldStateContextFragment {
            fragment: RenderedWorldStateFragment::new("developer", Self::MARKERS, input_text(text)),
            content_kind: ContentItemKind(Self::KIND.to_owned()),
        };
        (
            Some(snapshot),
            vec![WorldStateUpdate::fragment(fragment).standalone()],
        )
    }
}

#[cfg(test)]
#[path = "multi_agent_usage_hint_tests.rs"]
mod tests;
