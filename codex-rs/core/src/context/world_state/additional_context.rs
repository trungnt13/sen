//! Renders client input as standalone items. WorldState tracks their fingerprints and history IDs.

use super::DEFERRED_VALUES;
use super::DeferredWorldStateKeys;
use super::INPUT_SECTIONS;
use super::PreviousSectionState;
use super::SectionTransition;
use super::WorldState;
use super::WorldStateHash;
use super::WorldStateSection;
use super::WorldStateSnapshot;
use super::WorldStateUpdate;
use crate::session::SubmittedAdditionalContext;
use crate::session::turn_context::TurnContext;
use codex_context_fragments::AnnotatedContent;
use codex_context_fragments::RenderedFragment;
use codex_features::Feature;
use codex_history::ResponseItemEnvelope;
use codex_otel::ADDITIONAL_CONTEXT_COUNT_METRIC;
use codex_otel::ADDITIONAL_CONTEXT_VALUE_BYTES_BUCKETS;
use codex_otel::ADDITIONAL_CONTEXT_VALUE_BYTES_METRIC;
use codex_otel::SessionTelemetry;
use codex_protocol::ResponseItemId;
use codex_protocol::models::ContentItemKind;
use codex_protocol::models::ContentItemMetadata;
use codex_protocol::models::FunctionCallOutputPayload;
use codex_protocol::models::ResponseItem;
use codex_protocol::openai_models::ModelInfo;
use codex_protocol::protocol::AdditionalContextEntry;
use codex_protocol::protocol::AdditionalContextKind;
use codex_thread_context_ids::ThreadContextIds;
use codex_utils_output_truncation::with_serialization_allowance;
use codex_utils_string::approx_bytes_for_tokens;
use codex_utils_string::truncate_middle_with_token_budget;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::collections::HashMap;

const MAX_ADDITIONAL_CONTEXT_VALUE_TOKENS: usize = 10_000;
const MAX_DERIVED_TOOL_NAME_CHARS: usize = 128;

/// A transition in the submitted map, not a change of delivery route. This
/// notice belongs to history, never to the active entries pinned at compaction.
pub(super) enum ClientTransition {
    Start,
    Clear,
    Reset,
    Keys(String),
}

impl ClientTransition {
    pub(super) fn update(&self) -> WorldStateUpdate {
        let text = match self {
            Self::Start => "Client context entries stay active across turns until explicitly replaced or removed. No update means unchanged.".to_owned(),
            Self::Reset => "Discard prior client context and its deferred index. The following entries, including developer tags and agent outputs, are the active client context.".to_owned(),
            Self::Clear => {
                "All prior client additional context is now inactive, including its deferred keys."
                    .to_owned()
            }
            Self::Keys(keys) => format!(
                "Client additional context keys no longer active (including deferred): {keys}. Other entries remain active."
            ),
        };
        WorldStateUpdate::item(message("developer", "transition", text))
    }
}

impl WorldState {
    pub(super) fn note_client_transition(
        &mut self,
        previous: Option<&SubmittedAdditionalContext>,
        current: &SubmittedAdditionalContext,
    ) {
        let Some(previous) = previous else {
            if !current.entries.is_empty() {
                self.client_transition = Some(ClientTransition::Start);
            }
            return;
        };
        if previous.revision == current.revision {
            return;
        }
        if current.entries.is_empty() {
            self.client_transition = Some(ClientTransition::Clear);
            return;
        }
        let mut keys = Vec::new();
        let mut bytes = 2;
        for (key, entry) in previous.entries.iter() {
            if let Some(next) = current.entries.get(key) {
                // A new name or authority cannot supersede the old rendering
                // by value alone: the model may never have seen the map key.
                if entry.kind != next.kind
                    || (entry.name != next.name
                        && output_name(key, entry) != output_name(key, next))
                {
                    self.client_transition = Some(ClientTransition::Reset);
                    return;
                }
                continue;
            }
            // Only quote short, unambiguous identifiers in a harness message.
            // Never interpolate free text or guess a rendered tool alias.
            bytes += key.len() + 3;
            if key.is_empty()
                || key.len() > MAX_DERIVED_TOOL_NAME_CHARS
                || bytes > 512
                || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                || entry.name.as_ref().is_some_and(|name| name != key)
            {
                self.client_transition = Some(ClientTransition::Reset);
                return;
            }
            keys.push(key.as_str());
        }
        if keys.is_empty() {
            return;
        }
        // A surviving output may share a removed key's name after aliasing,
        // sanitization or truncation. Redisplay it after the reset in that case.
        for (key, entry) in current.entries.iter() {
            if entry.kind == AdditionalContextKind::Untrusted
                && keys
                    .binary_search(&output_name(key, entry).as_str())
                    .is_ok()
            {
                self.client_transition = Some(ClientTransition::Reset);
                return;
            }
        }
        self.client_transition = Some(ClientTransition::Keys(serde_json::json!(keys).to_string()));
    }
}

/// A delivered client submission replaces the active sources. Extension inputs only update their own keys.
pub(crate) struct AdditionalContextState {
    items: Vec<(String, ResponseItem)>,
    ids: ThreadContextIds,
    extend: bool,
}

type Snapshot = BTreeMap<String, (WorldStateHash, ResponseItemId)>;

impl AdditionalContextState {
    pub(crate) fn new<'a>(
        entries: impl IntoIterator<Item = (&'a String, &'a AdditionalContextEntry)>,
        tool_outputs: bool,
        telemetry: &SessionTelemetry,
        ids: &ThreadContextIds,
    ) -> Self {
        let items = entries
            .into_iter()
            .map(|(key, entry)| {
                let (value, original_tokens) = truncate_middle_with_token_budget(
                    &entry.value,
                    MAX_ADDITIONAL_CONTEXT_VALUE_TOKENS,
                );
                Self::record_metrics(entry, value.len(), original_tokens.is_some(), telemetry);
                let item = match entry.kind {
                    AdditionalContextKind::Untrusted if tool_outputs => {
                        ResponseItem::FunctionCallOutput {
                            id: None,
                            call_id: None,
                            name: Some(output_name(key, entry)),
                            namespace: Some("agent".to_owned()),
                            output: FunctionCallOutputPayload::from_text(value),
                            internal_chat_message_metadata_passthrough: None,
                        }
                    }
                    AdditionalContextKind::Untrusted => message(
                        "user",
                        key,
                        format!("<external_{key}>{value}</external_{key}>"),
                    ),
                    AdditionalContextKind::Application => {
                        message("developer", key, format!("<{key}>{value}</{key}>"))
                    }
                };
                (key.clone(), item)
            })
            .collect();
        Self {
            items,
            ids: ids.clone(),
            extend: false,
        }
    }

    pub(crate) fn extending(mut self) -> Self {
        self.extend = true;
        self
    }

    pub(crate) fn matches_user_text(text: &str) -> bool {
        text.trim()
            .strip_prefix("<external_")
            .and_then(|rest| rest.split_once('>'))
            .is_some_and(|(key, rest)| rest.ends_with(&format!("</external_{key}>")))
    }

    fn record_metrics(
        entry: &AdditionalContextEntry,
        bounded_bytes: usize,
        truncated: bool,
        telemetry: &SessionTelemetry,
    ) {
        let kind = match entry.kind {
            AdditionalContextKind::Untrusted => "untrusted",
            AdditionalContextKind::Application => "application",
        };
        let truncated = truncated.to_string();
        let mut tags = vec![("kind", kind), ("truncated", truncated.as_str())];
        if let Some(name) = entry.name.as_deref() {
            tags.push(("name", name));
        }
        telemetry.counter(ADDITIONAL_CONTEXT_COUNT_METRIC, /*inc*/ 1, &tags);
        for (stage, bytes) in [("before", entry.value.len()), ("after", bounded_bytes)] {
            let mut size_tags = tags.clone();
            size_tags.push(("stage", stage));
            telemetry.histogram_with_boundaries(
                ADDITIONAL_CONTEXT_VALUE_BYTES_METRIC,
                i64::try_from(bytes).unwrap_or(i64::MAX),
                ADDITIONAL_CONTEXT_VALUE_BYTES_BUCKETS.as_slice(),
                &size_tags,
            );
        }
    }
}

impl WorldStateSection for AdditionalContextState {
    const ID: &'static str = "additional_context";
    type Snapshot = Snapshot;

    fn should_persist(&self) -> bool {
        !self.items.is_empty()
    }

    fn render_diff(
        &self,
        previous: PreviousSectionState<'_, Self::Snapshot>,
    ) -> SectionTransition<Self::Snapshot> {
        let previous = match previous {
            PreviousSectionState::Known(previous) => Some(previous),
            PreviousSectionState::Absent | PreviousSectionState::Unknown => None,
        };
        let mut snapshot = previous
            .filter(|_| self.extend)
            .cloned()
            .unwrap_or_default();
        let mut updates = Vec::new();
        for (key, item) in &self.items {
            let hash = WorldStateHash::from_json(&serde_json::json!(item));
            if let Some((old_hash, id)) = previous.and_then(|entries| entries.get(key))
                && *old_hash == hash
            {
                snapshot.insert(key.clone(), (hash, id.clone()));
                continue;
            }
            let Some(prefix) = item.id_prefix() else {
                unreachable!("additional context has an item ID")
            };
            let id = self.ids.next_item(prefix);
            let mut item = item.clone();
            item.set_id(Some(id.clone()));
            updates.push(WorldStateUpdate::item(item));
            snapshot.insert(key.clone(), (hash, id));
        }
        (Some(snapshot), updates)
    }
}

impl WorldStateSnapshot {
    /// Steps have no new client submission. Carry the delivered sections forward unchanged.
    pub(crate) fn retain_input_context(&mut self, previous: &Self) {
        for id in INPUT_SECTIONS.into_iter().chain([DEFERRED_VALUES]) {
            if let Some(context) = previous.sections.get(id) {
                self.sections.insert(id.to_owned(), context.clone());
            }
        }
    }
}

/// Full active envelopes from live history, including tool outputs shortened for the prompt.
#[derive(Default)]
pub(crate) struct ActiveInputContext<'a>(HashMap<ResponseItemId, &'a ResponseItemEnvelope>);

impl<'a> ActiveInputContext<'a> {
    pub(crate) fn from_history(history: &'a crate::context_manager::ContextManager) -> Self {
        let Some(baseline) = history.world_state_baseline() else {
            return Self::default();
        };
        let mut active: std::collections::HashSet<_> = INPUT_SECTIONS
            .into_iter()
            .filter_map(|id| baseline.section(id))
            .filter_map(|section| Snapshot::deserialize(section).ok())
            .flat_map(BTreeMap::into_values)
            .map(|(_, id)| id)
            .collect();
        if active.is_empty() {
            return Self::default();
        }
        Self(
            history
                .annotated_items()
                .iter()
                .filter_map(|item| {
                    let id = item.id()?;
                    active.take(id).map(|id| (id, item))
                })
                .collect(),
        )
    }

    pub(crate) fn contains(&self, item: &ResponseItemEnvelope) -> bool {
        item.id().is_some_and(|id| self.0.contains_key(id))
    }

    pub(crate) fn retain(
        &self,
        items: &[ResponseItemEnvelope],
        selected: &mut BTreeMap<usize, ResponseItemEnvelope>,
    ) {
        if self.0.is_empty() {
            return;
        }
        for (index, item) in items.iter().enumerate() {
            if let Some(&original) = item.id().and_then(|id| self.0.get(id)) {
                selected.insert(index, original.clone());
            }
        }
    }
}

pub(super) fn message(role: &'static str, key: &str, text: String) -> ResponseItem {
    let content = AnnotatedContent::text(
        text,
        ContentItemKind(format!("additional_content.{key}")),
        ContentItemMetadata::harness(),
    );
    RenderedFragment::new(role, content).into()
}

pub(super) fn output_name(key: &str, entry: &AdditionalContextEntry) -> String {
    entry
        .name
        .clone()
        .unwrap_or_else(|| tool_name_from_key(key))
}

fn tool_name_from_key(key: &str) -> String {
    let derived: String = key
        .chars()
        .map(|ch| if ch == ' ' { '_' } else { ch })
        .filter(|ch| ch.is_ascii_alphanumeric() || *ch == '_')
        .take(MAX_DERIVED_TOOL_NAME_CHARS)
        .collect();
    if derived.is_empty() {
        "untrusted_content".to_owned()
    } else {
        derived
    }
}

pub(super) fn shadows_index(turn: &TurnContext, key: &str, entry: &AdditionalContextEntry) -> bool {
    key == DeferredWorldStateKeys::ID
        || (entry.kind == AdditionalContextKind::Untrusted
            && turn.config.features.enabled(Feature::UntrustedAsToolOutput)
            && entry.name.as_deref().map_or_else(
                || tool_name_from_key(key) == DeferredWorldStateKeys::ID,
                |name| name == DeferredWorldStateKeys::ID,
            ))
}

pub(super) fn index_fits(turn: &TurnContext, model: &ModelInfo, bytes: usize) -> bool {
    // Check the actual escaped JSON, not the sum of key lengths. Named tool
    // outputs also pass through the history budget, including on replay.
    bytes <= approx_bytes_for_tokens(MAX_ADDITIONAL_CONTEXT_VALUE_TOKENS)
        && (!turn.config.features.enabled(Feature::UntrustedAsToolOutput)
            || bytes <= with_serialization_allowance(model.truncation_policy.into()).byte_budget())
}
