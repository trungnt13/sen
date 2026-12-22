//! Owns model context in both window modes. Ordinary windows retain model-switch behavior;
//! incremental windows record the base and refresh instructions without replacing their prefix.

use super::PreviousSectionState;
use super::SectionTransition;
use super::WorldStateHash;
use super::WorldStateSection;
use super::WorldStateUpdate;
use crate::context::BaseInstructionsFragment;
use crate::context::ContextualUserFragment;
use crate::context::ModelInstructions;
use crate::context::ModelSwitchInstructions;
use crate::context::environment_context::push_xml_escaped_text;
use codex_context_fragments::AnnotatedContent;
use codex_context_fragments::RenderedFragment;
use codex_protocol::models::ContentItemKind;
use codex_protocol::models::ContentItemMetadata;
use codex_protocol::protocol::SessionSource;
use codex_protocol::protocol::SubAgentSource;
use codex_protocol::protocol::ThreadSource;
use serde::Deserialize;
use serde::Serialize;

/// Ordinary windows and older rollouts record only the model.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub(crate) enum ModelInstructionsSnapshot {
    WithInstructions {
        model: String,
        instructions: WorldStateHash,
    },
    ModelOnly(String),
}

/// Model identity and instructions relevant to the current window.
#[derive(Clone, Debug)]
pub(crate) struct ModelInstructionsState {
    /// The current tracking format is chosen by window mode, independently of saved state.
    snapshot: ModelInstructionsSnapshot,
    /// Ordinary-window fallback when the saved model snapshot is unavailable.
    previous_model: Option<String>,
    instructions: String,
    suppress_model_change_announcements: bool,
    pub(crate) reassert_unhashed_instructions: bool,
}

impl ModelInstructionsState {
    pub(crate) fn new(model: &str, previous_model: Option<&str>, instructions: String) -> Self {
        Self {
            snapshot: ModelInstructionsSnapshot::ModelOnly(model.to_string()),
            previous_model: previous_model.map(str::to_string),
            instructions,
            suppress_model_change_announcements: false,
            reassert_unhashed_instructions: false,
        }
    }

    pub(crate) fn for_incremental_tools(
        model: &str,
        instructions: String,
        suppress_model_change_announcements: bool,
    ) -> Self {
        let instructions = BaseInstructionsFragment(instructions);
        let instructions_hash = WorldStateHash::from_fragment(&instructions);
        Self {
            snapshot: ModelInstructionsSnapshot::WithInstructions {
                model: model.to_string(),
                instructions: instructions_hash,
            },
            previous_model: None,
            instructions: instructions.0,
            suppress_model_change_announcements,
            reassert_unhashed_instructions: false,
        }
    }
}

impl WorldStateSection for ModelInstructionsState {
    const ID: &'static str = "model";
    type Snapshot = ModelInstructionsSnapshot;

    fn can_defer(&self) -> bool {
        false
    }

    fn matches_legacy_fragment(role: &str, text: &str) -> bool {
        role == "developer" && ModelSwitchInstructions::matches_text(text)
    }

    fn has_current_retained_fragment_matcher(&self) -> bool {
        matches!(self.snapshot, ModelInstructionsSnapshot::ModelOnly(_))
    }

    fn matches_retained_fragment(role: &str, text: &str) -> bool {
        Self::matches_legacy_fragment(role, text)
    }

    fn render_diff(
        &self,
        previous: PreviousSectionState<'_, Self::Snapshot>,
    ) -> SectionTransition<Self::Snapshot> {
        let (model, instructions_hash) = match &self.snapshot {
            ModelInstructionsSnapshot::ModelOnly(model) => (model, None),
            ModelInstructionsSnapshot::WithInstructions {
                model,
                instructions,
            } => (model, Some(instructions)),
        };
        if instructions_hash.is_some() && !matches!(previous, PreviousSectionState::Known(_)) {
            // Like tools, reassert full setup when the comparison state is missing.
            if self.instructions.is_empty() {
                return (Some(self.snapshot.clone()), Vec::new());
            }
            return (
                Some(self.snapshot.clone()),
                vec![WorldStateUpdate::prefix_item(ContextualUserFragment::into(
                    BaseInstructionsFragment(self.instructions.clone()),
                ))],
            );
        }
        let (previous_model, previous_instructions_hash) = match previous {
            PreviousSectionState::Known(ModelInstructionsSnapshot::ModelOnly(model)) => {
                (Some(model), None)
            }
            PreviousSectionState::Known(ModelInstructionsSnapshot::WithInstructions {
                model,
                instructions,
            }) if instructions_hash.is_some() => (Some(model), Some(instructions)),
            // Ordinary windows keep their fallback for an unrecognized incremental snapshot.
            PreviousSectionState::Known(ModelInstructionsSnapshot::WithInstructions { .. })
            | PreviousSectionState::Unknown
            | PreviousSectionState::Absent => (self.previous_model.as_ref(), None),
        };
        let model_changed = previous_model.is_some_and(|previous| previous != model);
        // A legacy model-only snapshot cannot confirm an explicit role override.
        let instructions_changed = instructions_hash.is_some_and(|current| {
            previous_instructions_hash.map_or(
                model_changed || self.reassert_unhashed_instructions,
                |previous| previous != current,
            )
        });
        let announce_model = model_changed && !self.suppress_model_change_announcements;
        if instructions_hash.is_some() && !announce_model && !instructions_changed {
            return (model_changed.then(|| self.snapshot.clone()), Vec::new());
        }
        let fragment: Option<super::WorldStateFragment> = if instructions_hash.is_some() {
            Some(Box::new(ModelInstructions {
                model: announce_model.then(|| model.clone()),
                instructions: instructions_changed.then(|| self.instructions.clone()),
            }))
        } else {
            (model_changed && !self.instructions.is_empty()).then(|| {
                Box::new(ModelSwitchInstructions::new(self.instructions.clone()))
                    as super::WorldStateFragment
            })
        };
        (
            Some(self.snapshot.clone()),
            WorldStateUpdate::optional_standalone_boxed_fragment(fragment),
        )
    }
}

/// Independent of model instructions: custom instructions can be identical across models.
pub(crate) struct CurrentAgentState(String);

impl CurrentAgentState {
    pub(crate) fn for_session(
        source: &SessionSource,
        thread: Option<&ThreadSource>,
        model: &str,
    ) -> Option<Self> {
        let role = match (source, thread) {
            (SessionSource::Internal(_), _)
            | (_, Some(ThreadSource::GuardianReview | ThreadSource::MemoryConsolidation)) => {
                return None;
            }
            (SessionSource::SubAgent(SubAgentSource::ThreadSpawn { .. }), _)
            | (_, Some(ThreadSource::Subagent)) => "subagent",
            (SessionSource::SubAgent(_), _) => return None,
            (_, None | Some(ThreadSource::User | ThreadSource::Feature(_))) => "root",
        };
        let mut text = format!("<current_agent role=\"{role}\" model=\"");
        push_xml_escaped_text(&mut text, model);
        text.push_str("\"/>");
        Some(Self(text))
    }
}

impl WorldStateSection for CurrentAgentState {
    const ID: &'static str = "current_agent";
    type Snapshot = String;

    fn can_defer(&self) -> bool {
        false
    }

    fn render_diff(&self, previous: PreviousSectionState<'_, String>) -> SectionTransition<String> {
        if matches!(previous, PreviousSectionState::Known(text) if text == &self.0) {
            return (None, Vec::new());
        }
        let content = AnnotatedContent::text(
            self.0.clone(),
            ContentItemKind("current_agent.identity".to_owned()),
            ContentItemMetadata::harness(),
        );
        let fragment = RenderedFragment::new("developer", content);
        (
            Some(self.0.clone()),
            vec![WorldStateUpdate::item(fragment.into())],
        )
    }
}

#[cfg(test)]
#[path = "model_tests.rs"]
mod tests;
