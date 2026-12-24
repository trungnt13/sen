//! Delivery view of the thread's current submission. Built-in world state stays eager.
use super::AdditionalContextState;
use super::ContextDelivery;
use super::PreviousSectionState;
use super::SectionTransition;
use super::WorldState;
use super::WorldStateSection;
use super::WorldStateUpdate;
use super::additional_context;
use crate::session::SubmittedAdditionalContext;
use crate::session::turn_context::TurnContext;
use crate::tools::handlers::get_additional_context;
use codex_features::Feature;
use codex_otel::AdditionalContextVolume;
use codex_protocol::openai_models::ModelInfo;
use codex_protocol::protocol::AdditionalContextEntry;
use codex_protocol::protocol::AdditionalContextKind;
use codex_thread_context_ids::ThreadContextIds;
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::sync::Arc;

/// Only the model settings that affect selection and safe rendering matter.
#[derive(PartialEq)]
struct GetterRoute {
    truncation: codex_protocol::openai_models::TruncationPolicyConfig,
    eager_keys: Option<Vec<String>>,
}

impl From<&ModelInfo> for GetterRoute {
    fn from(model: &ModelInfo) -> Self {
        Self {
            truncation: model.truncation_policy,
            eager_keys: model.injected_additional_context_keys.clone(),
        }
    }
}

/// A missing route is unavailable; an empty key set on a live route is ready.
#[derive(Default)]
pub(crate) struct DeferredWorldState {
    keys: BTreeSet<String>,
    pub(crate) source: SubmittedAdditionalContext,
    route: Option<GetterRoute>,
}

impl DeferredWorldState {
    pub(crate) fn prepare(turn: &TurnContext, model: Option<&ModelInfo>) -> bool {
        let route = model.map(GetterRoute::from);
        if turn
            .extension_data
            .get::<Self>()
            .is_some_and(|view| view.route == route)
        {
            return false;
        }
        turn.extension_data.insert(Self {
            route,
            ..Self::default()
        });
        true
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.route.is_some() && self.keys.is_empty()
    }

    pub(crate) fn get(&self, key: &str) -> Option<Arc<str>> {
        self.keys
            .get(key)
            .map(|key| Arc::from(self.source.entries[key].value.as_str()))
    }

    fn index(&self, turn: &TurnContext) -> AdditionalContextEntry {
        let mut index =
            serde_json::json!({"getter": get_additional_context::FUNCTION, "keys": self.keys});
        if turn.config.features.enabled(Feature::UntrustedAsToolOutput) {
            let mut aliases = BTreeMap::new();
            for key in &self.keys {
                let name = additional_context::output_name(key, &self.source.entries[key]);
                if name != *key {
                    aliases.insert(key, name);
                }
            }
            if !aliases.is_empty() {
                index["agent_output_names"] = serde_json::json!(aliases);
            }
        }
        let revision = self.source.index_revision();
        if revision != 0 {
            index["revision"] = revision.into();
        }
        AdditionalContextEntry::new(index.to_string(), AdditionalContextKind::Untrusted)
    }
}

impl WorldState {
    pub(crate) fn input_state(
        task_source: Option<&str>,
        turn: &TurnContext,
        model: &ModelInfo,
        mut input: SubmittedAdditionalContext,
        previous: Option<&SubmittedAdditionalContext>,
        ids: &ThreadContextIds,
        delivery: ContextDelivery,
    ) -> Self {
        const SMALL_ENTRY_BYTES: usize = 512;
        const EAGER_BUDGET_BYTES: usize = 2048;
        if let Some(prior) = previous {
            input.revision = prior
                .revision
                .saturating_add(u64::from(prior.entries != input.entries));
        }
        let available = turn
            .extension_data
            .get::<DeferredWorldState>()
            .is_some_and(|view| view.route.is_some());
        let limit = additional_context::eager_byte_limit(turn, model);
        let mut view = DeferredWorldState {
            keys: BTreeSet::new(),
            source: input.clone(),
            route: available.then(|| GetterRoute::from(model)),
        };
        let mut protect_small = true;
        let (mut volume, index) = loop {
            let mut usable = available && delivery != ContextDelivery::Superseded;
            let mut volume = AdditionalContextVolume::default();
            let mut remaining = EAGER_BUDGET_BYTES;
            let mut medium = None;
            let mut displaced = false;
            for (key, entry) in input.entries.iter() {
                usable = usable && !additional_context::shadows_index(turn, key, entry);
                if entry.kind != AdditionalContextKind::Untrusted
                    || Some(key.as_str()) == task_source
                    || matches!(key.as_str(), "automation_run" | "goal_objective")
                    || model
                        .injected_additional_context_keys
                        .as_ref()
                        .is_some_and(|listed| listed.contains(key))
                {
                    continue;
                }
                volume.eligible_count += 1;
                volume.eligible_bytes += entry.value.len();
                if !usable {
                    continue;
                }
                // Stable key order; include estimated framing, not just value bytes.
                let cost = 64
                    + 2 * key.len()
                    + entry.name.as_ref().map_or(0, String::len)
                    + entry.value.len();
                if cost <= remaining.min(SMALL_ENTRY_BYTES) {
                    if !protect_small || entry.value.len() <= limit {
                        remaining -= cost;
                        continue;
                    }
                    displaced = true;
                } else if cost <= remaining && entry.value.len() <= limit {
                    medium.get_or_insert((key, cost));
                }
                view.keys.insert(key.clone());
                volume.deferred_bytes += entry.value.len();
            }
            if let Some((key, cost)) = medium
                && cost <= remaining
            {
                view.keys.remove(key);
                volume.deferred_bytes -= input.entries[key].value.len();
            }
            if usable && !view.keys.is_empty() {
                // Only changed values in the final deferred view need a revision.
                if let Some(prior) = previous {
                    let changed = prior.revision != input.revision
                        && view.keys.iter().any(|key| {
                            prior
                                .entries
                                .get(key)
                                .is_some_and(|old| old.value != input.entries[key].value)
                        });
                    view.source.index_revision = (!changed).then(|| prior.index_revision());
                }
                let index = view.index(turn);
                if index.value.len() <= limit {
                    break (volume, Some(index));
                }
                // Retry only when a restrictive history policy displaced small
                // fields. Prefer clipping them to losing the entire index.
                if displaced {
                    protect_small = false;
                    view.keys.clear();
                    continue;
                }
            }
            view.keys.clear();
            if let Some(prior) = previous {
                view.source.index_revision = Some(prior.index_revision());
            }
            volume.deferred_bytes = 0;
            break (volume, None);
        };
        volume.deferred_count = view.keys.len();
        let mut state = Self::default();
        if delivery != ContextDelivery::Reselect {
            volume.record();
            state.note_client_transition(previous, &input);
        }
        let outputs = turn.config.features.enabled(Feature::UntrustedAsToolOutput);
        let index_key = DeferredWorldStateKeys::ID.to_owned();
        state.add_section(DeferredWorldStateKeys(AdditionalContextState::new(
            index.iter().map(|entry| (&index_key, entry)),
            outputs,
            &turn.session_telemetry,
            ids,
        )));
        state.add_section(AdditionalContextState::new(
            input
                .entries
                .iter()
                .filter(|(key, _)| !view.keys.contains(*key)),
            outputs,
            &turn.session_telemetry,
            ids,
        ));
        state.delivery = Some(view);
        state
    }
}

// Separate pins let a real client key collide with the reserved name on eager fallback.
pub(super) struct DeferredWorldStateKeys(AdditionalContextState);

impl WorldStateSection for DeferredWorldStateKeys {
    const ID: &'static str = "deferred_world_state_keys";
    type Snapshot = <AdditionalContextState as WorldStateSection>::Snapshot;

    fn should_persist(&self) -> bool {
        self.0.should_persist()
    }

    fn render_diff(
        &self,
        previous: PreviousSectionState<'_, Self::Snapshot>,
    ) -> SectionTransition<Self::Snapshot> {
        // Reset already dropped the baseline. Otherwise retire an advertised index once.
        let retire = !self.should_persist()
            && matches!(previous, PreviousSectionState::Known(keys) if !keys.is_empty());
        let (snapshot, mut updates) = self.0.render_diff(previous);
        if retire {
            updates.push(WorldStateUpdate::item(additional_context::message(
                "developer",
                "transition",
                "The previous deferred context index is inactive. No keys are deferred.".to_owned(),
            )));
        }
        (snapshot, updates)
    }
}
