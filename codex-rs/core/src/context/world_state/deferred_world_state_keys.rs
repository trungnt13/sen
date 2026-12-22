//! Announces deferred input and step keys without deferring the announcement itself.

use super::AdditionalContextState;
use super::PreviousSectionState;
use super::SectionTransition;
use super::WorldStateSection;
use super::WorldStateUpdate;
use super::additional_context::message;

/// Step builds register the index before selection. Delivery supplies the combined
/// input and step keys once the accepted submission is known.
pub(crate) enum DeferredWorldStateKeys {
    Unchanged,
    Update(AdditionalContextState),
}

impl WorldStateSection for DeferredWorldStateKeys {
    const ID: &'static str = "deferred_world_state_keys";
    type Snapshot = <AdditionalContextState as WorldStateSection>::Snapshot;

    fn can_defer(&self) -> bool {
        false
    }

    fn should_persist(&self) -> bool {
        matches!(self, Self::Update(index) if index.should_persist())
    }

    fn render_diff(
        &self,
        previous: PreviousSectionState<'_, Self::Snapshot>,
    ) -> SectionTransition<Self::Snapshot> {
        match self {
            Self::Unchanged => (None, Vec::new()),
            Self::Update(index) => {
                // A client reset already drops the comparison baseline. Otherwise
                // retire the last advertised index once, including on reselection.
                let retire = !index.should_persist()
                    && matches!(previous, PreviousSectionState::Known(keys) if !keys.is_empty());
                let (snapshot, mut updates) = index.render_diff(previous);
                if retire {
                    updates.push(WorldStateUpdate::item(message(
                        "developer",
                        "transition",
                        "The previous deferred context index is inactive. No keys are deferred."
                            .to_owned(),
                    )));
                }
                (snapshot, updates)
            }
        }
    }
}
