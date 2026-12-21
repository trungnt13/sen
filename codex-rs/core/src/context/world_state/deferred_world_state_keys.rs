//! Only delivered additional context is eligible. Built-in sections and extension
//! contributions keep their usual incremental updates, including revocations.

use super::AdditionalContextState;
use super::PreviousSectionState;
use super::SectionTransition;
use super::WorldState;
use super::WorldStateSection;
use super::additional_context::MAX_ADDITIONAL_CONTEXT_VALUE_TOKENS;
use super::additional_context::tool_name_from_key;
use crate::session::SubmittedAdditionalContext;
use crate::session::turn_context::TurnContext;
use codex_features::Feature;
use codex_otel::AdditionalContextVolume;
use codex_protocol::openai_models::ModelInfo;
use codex_protocol::protocol::AdditionalContextEntry;
use codex_protocol::protocol::AdditionalContextKind;
use codex_thread_context_ids::ThreadContextIds;
use codex_utils_output_truncation::with_serialization_allowance;
use codex_utils_string::approx_bytes_for_tokens;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::sync::Arc;

#[derive(Clone, Default, Deserialize)]
pub(crate) struct DeferredWorldState {
    pub(super) input: BTreeMap<String, Arc<str>>,
    #[serde(default)]
    pub(super) names: BTreeMap<String, String>,
    #[serde(default)]
    pub(super) revision: u64,
    #[serde(skip)]
    index_bytes: std::sync::OnceLock<usize>,
}

impl DeferredWorldState {
    pub(crate) fn is_empty(&self) -> bool {
        self.input.is_empty()
    }

    pub(crate) fn get(&self, key: &str) -> Option<Arc<str>> {
        self.input.get(key).cloned()
    }

    pub(crate) fn as_submission(&self) -> SubmittedAdditionalContext {
        SubmittedAdditionalContext(
            self.input
                .iter()
                .map(|(key, value)| {
                    (
                        key.clone(),
                        AdditionalContextEntry {
                            value: value.to_string(),
                            kind: AdditionalContextKind::Untrusted,
                            name: self.names.get(key).cloned(),
                        },
                    )
                })
                .collect(),
        )
    }

    fn index(&self) -> String {
        let keys = self.input.keys().collect::<Vec<_>>();
        let mut index = serde_json::json!({ "keys": keys });
        // A steer can invalidate a previously read value without changing the key list.
        if self.revision != 0 {
            index["revision"] = self.revision.into();
        }
        index.to_string()
    }

    fn index_fits(turn: &TurnContext, model: &ModelInfo, bytes: usize) -> bool {
        // Check the actual escaped JSON, not the sum of key lengths. Named tool
        // outputs also pass through the history budget, including on replay.
        bytes <= approx_bytes_for_tokens(MAX_ADDITIONAL_CONTEXT_VALUE_TOKENS)
            && (!turn.config.features.enabled(Feature::UntrustedAsToolOutput)
                || bytes
                    <= with_serialization_allowance(model.truncation_policy.into()).byte_budget())
    }

    pub(crate) fn fits(&self, turn: &TurnContext, model: &ModelInfo) -> bool {
        self.is_empty()
            || Self::index_fits(
                turn,
                model,
                *self.index_bytes.get_or_init(|| self.index().len()),
            )
    }
}

impl WorldState {
    pub(crate) fn input_state(
        task_source: Option<&str>,
        turn: &TurnContext,
        model: &ModelInfo,
        input: &SubmittedAdditionalContext,
        ids: &ThreadContextIds,
        extend: bool,
    ) -> Self {
        let mut state = Self::default();
        let render = |entries: &BTreeMap<String, AdditionalContextEntry>| {
            AdditionalContextState::new(
                entries,
                turn.config.features.enabled(Feature::UntrustedAsToolOutput),
                &turn.session_telemetry,
                ids,
            )
        };
        // A live store is installed only by the sampler after checking its router.
        let current = turn.extension_data.get::<DeferredWorldState>();
        let mut deferred = if extend {
            current.as_deref().cloned().unwrap_or_default()
        } else {
            DeferredWorldState::default()
        };
        let mut volume = AdditionalContextVolume::default();
        let mut eager = BTreeMap::new();
        let collision = current.is_some()
            && input.0.iter().any(|(key, entry)| {
                key == DeferredWorldStateKeys::ID
                    || (entry.kind == AdditionalContextKind::Untrusted
                        && turn.config.features.enabled(Feature::UntrustedAsToolOutput)
                        && entry.name.as_deref().map_or_else(
                            || tool_name_from_key(key) == DeferredWorldStateKeys::ID,
                            |name| name == DeferredWorldStateKeys::ID,
                        ))
            });
        for (key, entry) in &input.0 {
            let eligible = entry.kind == AdditionalContextKind::Untrusted
                && Some(key.as_str()) != task_source
                && !matches!(key.as_str(), "automation_run" | "goal_objective")
                && !model
                    .injected_additional_context_keys
                    .as_ref()
                    .is_some_and(|keys| keys.contains(key));
            if eligible {
                volume.eligible_count += 1;
                volume.eligible_bytes += entry.value.len();
            }
            if current.is_none() {
                continue;
            }
            deferred.names.remove(key);
            if eligible && !collision {
                deferred
                    .input
                    .insert(key.clone(), Arc::from(entry.value.as_str()));
                if let Some(name) = &entry.name {
                    deferred.names.insert(key.clone(), name.clone());
                }
            } else {
                deferred.input.remove(key);
                eager.insert(key.clone(), entry.clone());
            }
        }
        let entries = if let Some(current) = current {
            let mut index = BTreeMap::new();
            if !deferred.is_empty() {
                deferred.revision = current.revision;
                if current.input.keys().eq(deferred.input.keys()) && current.input != deferred.input
                {
                    deferred.revision = deferred.revision.saturating_add(1);
                }
                let json = deferred.index();
                if !collision && DeferredWorldState::index_fits(turn, model, json.len()) {
                    deferred.index_bytes = json.len().into();
                    volume.deferred_count = volume.eligible_count;
                    volume.deferred_bytes = volume.eligible_bytes;
                    index.insert(
                        DeferredWorldStateKeys::ID.to_owned(),
                        AdditionalContextEntry::new(json, AdditionalContextKind::Untrusted),
                    );
                } else {
                    // Include prior active keys on an overflowing extension, not just the delta.
                    eager.extend(deferred.as_submission().0);
                    deferred = DeferredWorldState::default();
                }
            }
            state.add_section(DeferredWorldStateKeys(render(&index)));
            turn.extension_data.insert(deferred);
            &eager
        } else {
            // Remove an earlier active index when a switch makes the getter unavailable.
            state.add_section(DeferredWorldStateKeys(render(&BTreeMap::new())));
            &input.0
        };
        // Count original client submissions, not inherited or re-rendered values.
        if !extend {
            volume.record();
        }
        if !extend || !entries.is_empty() {
            let section = render(entries);
            state.add_section(if extend { section.extending() } else { section });
        }
        state
    }
}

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
        self.0.render_diff(previous)
    }
}
