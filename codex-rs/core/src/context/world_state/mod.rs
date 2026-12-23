mod additional_context;
mod agents_md;
mod apps_instructions;
mod collaboration_mode;
mod command_sessions;
mod compact_permissions;
mod context_window_guidance;
mod deferred_world_state_keys;
mod environment;
mod environments_instructions;
mod managed_developer_instructions;
mod model;
mod model_catalog;
mod multi_agent_usage_hint;
mod permissions;
mod persistent_mode;
mod plugins_instructions;
mod realtime;
#[cfg(test)]
pub(crate) mod test_support;
mod tools;
mod top_level_tools;

use crate::AgentSessionReader;
use crate::context::ContextualUserFragment;
use crate::context::TokenBudgetContext;
use crate::session::SubmittedAdditionalContext;
use crate::session::turn_context::TurnContext;
use crate::tools::handlers::get_additional_context;
use codex_extension_api::PreviousWorldStateSection;
use codex_extension_api::RenderedWorldStateFragment;
use codex_extension_api::WorldStateSectionContribution;
use codex_features::Feature;
use codex_otel::AdditionalContextVolume;
use codex_protocol::ThreadId;
use codex_protocol::models::ContentItem;
use codex_protocol::models::ContentItemKind;
use codex_protocol::models::ResponseItem;
use codex_protocol::openai_models::ModelInfo;
use codex_protocol::protocol::AdditionalContextEntry;
use codex_protocol::protocol::AdditionalContextKind;
use codex_thread_context_ids::ThreadContextIds;
use indexmap::IndexMap;
use serde::Deserialize;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Map;
use serde_json::Value;
use sha1::Digest;
use sha1::Sha1;
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::fmt;
use std::sync::Arc;

pub(crate) use additional_context::ActiveInputContext;
pub(crate) use additional_context::AdditionalContextState;
pub(crate) use agents_md::AgentsMdState;
pub(crate) use apps_instructions::AppsInstructionsState;
pub(crate) use collaboration_mode::CollaborationModeState;
pub(crate) use command_sessions::CommandSession;
pub(crate) use command_sessions::CommandSessionStatus;
pub(crate) use command_sessions::CommandSessionsState;
pub(crate) use compact_permissions::CompactPermissionsState;
pub(crate) use context_window_guidance::ContextWindowGuidanceState;
pub(crate) use deferred_world_state_keys::DeferredWorldStateKeys;
pub(crate) use environment::EnvironmentContextMode;
pub(crate) use environment::EnvironmentInfo;
pub(crate) use environment::EnvironmentState;
pub(crate) use environment::EnvironmentsState;
use environment::RenderedEnvironments;
pub(crate) use environment::format_agent_paths;
pub(crate) use environment::network_from_turn_context;
pub(crate) use environments_instructions::EnvironmentsInstructionsState;
pub(crate) use managed_developer_instructions::ManagedDeveloperInstructions;
pub(crate) use managed_developer_instructions::ManagedDeveloperInstructionsState;
pub(crate) use managed_developer_instructions::validate_managed_developer_instructions;
pub(crate) use model::CurrentAgentState;
pub(crate) use model::ModelInstructionsState;
pub(crate) use model_catalog::ModelCatalogChange;
pub(crate) use model_catalog::ModelCatalogState;
pub(crate) use multi_agent_usage_hint::MultiAgentGuidanceState;
pub(crate) use multi_agent_usage_hint::MultiAgentUsageHintState;
pub(crate) use permissions::PermissionDescription;
pub(crate) use permissions::PermissionsState;
pub(crate) use persistent_mode::PersistentModeState;
pub(crate) use persistent_mode::PersistentTurnBudgetState;
pub(crate) use plugins_instructions::PluginsInstructionsState;
pub(crate) use realtime::RealtimeState;
pub(crate) use tools::NamespaceFormat;
pub(crate) use tools::ToolsState;
pub(crate) use top_level_tools::IncrementalToolsUpdate;
pub(crate) use top_level_tools::TopLevelToolsState;

/// One contribution to model context and its placement policy.
pub(crate) struct WorldStateUpdate {
    pub(crate) placement: Placement,
    pub(crate) content: WorldStateUpdateContent,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Placement {
    /// A separate item placed at the front when assembling initial context.
    Prefix,
    Standalone,
    Mergeable,
}

pub(crate) type WorldStateFragment = Box<dyn ContextualUserFragment + Send>;

pub(crate) enum WorldStateUpdateContent {
    Fragment(WorldStateFragment),
    Environment(Box<RenderedEnvironments>),
    Item(Box<ResponseItem>),
}

impl WorldStateUpdateContent {
    pub(crate) fn into_fragment(self) -> Result<WorldStateFragment, Box<ResponseItem>> {
        match self {
            Self::Fragment(fragment) => Ok(fragment),
            Self::Environment(environment) => Ok(environment),
            Self::Item(item) => Err(item),
        }
    }
}

impl WorldStateUpdate {
    pub(crate) fn fragment(fragment: impl ContextualUserFragment + Send + 'static) -> Self {
        Self::boxed_fragment(Box::new(fragment))
    }

    fn boxed_fragment(fragment: WorldStateFragment) -> Self {
        Self {
            placement: Placement::Mergeable,
            content: WorldStateUpdateContent::Fragment(fragment),
        }
    }

    pub(crate) fn optional_boxed_fragment(fragment: Option<WorldStateFragment>) -> Vec<Self> {
        fragment.into_iter().map(Self::boxed_fragment).collect()
    }

    pub(crate) fn optional_standalone_boxed_fragment(
        fragment: Option<WorldStateFragment>,
    ) -> Vec<Self> {
        fragment
            .into_iter()
            .map(Self::boxed_fragment)
            .map(Self::standalone)
            .collect()
    }

    pub(crate) fn standalone(mut self) -> Self {
        self.placement = Placement::Standalone;
        self
    }

    pub(crate) fn item(item: ResponseItem) -> Self {
        Self {
            placement: Placement::Standalone,
            content: WorldStateUpdateContent::Item(Box::new(item)),
        }
    }

    pub(crate) fn prefix_item(item: ResponseItem) -> Self {
        Self {
            placement: Placement::Prefix,
            content: WorldStateUpdateContent::Item(Box::new(item)),
        }
    }
}

pub(crate) type SectionTransition<S = Value> = (Option<S>, Vec<WorldStateUpdate>);

/// Separates the rendered window prefix from the remaining initial-context updates.
pub(crate) fn split_prefix_updates(
    updates: Vec<WorldStateUpdate>,
) -> (Vec<ResponseItem>, Vec<WorldStateUpdate>) {
    let mut prefix = Vec::new();
    let mut context = Vec::new();
    for update in updates {
        match update.placement {
            Placement::Prefix => prefix.push(match update.content.into_fragment() {
                Ok(fragment) => fragment.into_boxed_response_item(),
                Err(item) => *item,
            }),
            Placement::Standalone | Placement::Mergeable => context.push(update),
        }
    }
    (prefix, context)
}

trait ErasedWorldStateSection: Send + Sync {
    fn can_defer(&self) -> bool;

    fn is_window_prefix(&self) -> bool {
        false
    }

    fn include_in_full_context(&self) -> bool {
        true
    }

    fn matches_legacy_fragment(&self, role: &str, text: &str) -> bool;

    fn has_retained_fragment_matcher(&self) -> bool;

    fn matches_retained_fragment(&self, role: &str, text: &str) -> bool;

    fn needs_latest_fragment(&self) -> bool {
        false
    }

    fn render_diff(
        &self,
        previous: PreviousSectionState<'_, Value>,
        retained: Option<&str>,
    ) -> SectionTransition;
}

fn section_snapshot<S: WorldStateSection>(section: &S, snapshot: S::Snapshot) -> Option<Value> {
    if !WorldStateSection::should_persist(section) {
        return None;
    }
    let mut snapshot = match serde_json::to_value(snapshot) {
        Ok(snapshot) => snapshot,
        Err(err) => {
            tracing::error!(
                section_id = S::ID,
                %err,
                "failed to serialize world-state section snapshot"
            );
            return None;
        }
    };
    remove_null_object_fields(&mut snapshot);
    if snapshot.is_null() {
        tracing::error!(
            section_id = S::ID,
            "world-state section snapshot cannot be null"
        );
        return None;
    }
    Some(snapshot)
}

impl<S: WorldStateSection> ErasedWorldStateSection for S {
    fn can_defer(&self) -> bool {
        WorldStateSection::can_defer(self)
    }

    fn matches_legacy_fragment(&self, role: &str, text: &str) -> bool {
        WorldStateSection::matches_current_legacy_fragment(self, role, text)
    }

    fn has_retained_fragment_matcher(&self) -> bool {
        WorldStateSection::has_current_retained_fragment_matcher(self)
    }

    fn matches_retained_fragment(&self, role: &str, text: &str) -> bool {
        S::matches_retained_fragment(role, text)
    }

    fn needs_latest_fragment(&self) -> bool {
        S::NEEDS_LATEST_FRAGMENT
    }

    fn render_diff(
        &self,
        previous: PreviousSectionState<'_, Value>,
        retained: Option<&str>,
    ) -> SectionTransition {
        let typed_snapshot;
        let previous = match previous {
            PreviousSectionState::Known(previous) => {
                // Deserialize the borrowed snapshot without copying its JSON tree.
                match S::Snapshot::deserialize(previous) {
                    Ok(previous) => {
                        typed_snapshot = previous;
                        PreviousSectionState::Known(&typed_snapshot)
                    }
                    Err(err) => {
                        tracing::warn!(
                            section_id = S::ID,
                            %err,
                            "failed to restore world-state section snapshot"
                        );
                        PreviousSectionState::Unknown
                    }
                }
            }
            PreviousSectionState::Absent => PreviousSectionState::Absent,
            PreviousSectionState::Unknown => PreviousSectionState::Unknown,
        };
        let (snapshot, updates) = self.render_retained_diff(previous, retained);
        (
            snapshot.map(|snapshot| section_snapshot(self, snapshot).unwrap_or(Value::Null)),
            updates,
        )
    }
}

struct ExtensionWorldStateSection(WorldStateSectionContribution);

impl ErasedWorldStateSection for ExtensionWorldStateSection {
    fn can_defer(&self) -> bool {
        // Extensions can advance a checkpoint even when they emit no fragment.
        false
    }

    fn is_window_prefix(&self) -> bool {
        self.0.is_window_prefix()
    }

    fn include_in_full_context(&self) -> bool {
        self.0.include_in_full_context()
    }

    fn matches_legacy_fragment(&self, role: &str, text: &str) -> bool {
        self.0.matches_legacy_fragment(role, text)
    }

    fn has_retained_fragment_matcher(&self) -> bool {
        self.0.has_retained_fragment_matcher()
    }

    fn matches_retained_fragment(&self, role: &str, text: &str) -> bool {
        self.0.matches_retained_fragment(role, text)
    }

    fn render_diff(
        &self,
        previous: PreviousSectionState<'_, Value>,
        _retained: Option<&str>,
    ) -> SectionTransition {
        let previous = match previous {
            PreviousSectionState::Absent => PreviousWorldStateSection::Absent,
            PreviousSectionState::Unknown => PreviousWorldStateSection::Unknown,
            PreviousSectionState::Known(previous) => PreviousWorldStateSection::Known(previous),
        };
        let (snapshot, fragment) = self.0.render_diff(previous);
        let snapshot = snapshot.map(|mut snapshot| {
            remove_null_object_fields(&mut snapshot);
            snapshot
        });
        let updates = fragment
            .into_iter()
            .filter(|fragment| !self.0.is_window_prefix() || fragment.role() == "developer")
            .map(|fragment| {
                let update = WorldStateUpdate::fragment(WorldStateContextFragment {
                    fragment,
                    content_kind: ContentItemKind(format!("{}.instructions", self.0.id())),
                });
                if self.0.is_window_prefix() {
                    WorldStateUpdate {
                        placement: Placement::Prefix,
                        ..update
                    }
                } else {
                    update
                }
            })
            .collect();
        (snapshot, updates)
    }
}

struct WorldStateContextFragment {
    fragment: RenderedWorldStateFragment,
    content_kind: ContentItemKind,
}

impl ContextualUserFragment for WorldStateContextFragment {
    fn content_metadata(&self) -> codex_protocol::models::ContentItemMetadata {
        self.fragment.metadata().clone()
    }

    fn content_kind(&self) -> ContentItemKind {
        self.content_kind.clone()
    }

    fn role(&self) -> &'static str {
        self.fragment.role()
    }

    fn markers(&self) -> (&'static str, &'static str) {
        self.fragment.markers()
    }

    fn body(&self) -> ContentItem {
        self.fragment.body().clone()
    }

    fn type_markers() -> (&'static str, &'static str) {
        ("", "")
    }
}

/// What is known about a section's previously model-visible state.
pub(crate) enum PreviousSectionState<'a, T> {
    /// No persisted snapshot or matching fragment exists in retained history.
    Absent,
    /// Retained history contains the section, but its typed snapshot is unavailable.
    Unknown,
    /// The exact persisted snapshot is available.
    Known(&'a T),
}

/// A typed portion of the state visible to the model.
///
/// Implementations own how their current state is rendered relative to an
/// earlier snapshot of the same section. `ID` is persisted in rollouts and
/// must remain stable. `Snapshot` should contain only the comparison data
/// needed to decide what the model must be told next, and must not serialize
/// to null because merge-patch nulls represent deletion. Sections migrated
/// from older context can recognize their previous fragments through
/// `matches_legacy_fragment`.
pub(crate) trait WorldStateSection: Send + Sync + 'static {
    const ID: &'static str;
    type Snapshot: DeserializeOwned + Serialize;

    /// Whether history recovery needs the most recent match instead of any match.
    const NEEDS_LATEST_FRAGMENT: bool = false;

    /// Opt out when a full value cannot replace the section's normal updates,
    /// for example when a previous instruction must be revoked.
    fn can_defer(&self) -> bool {
        true
    }

    fn render_retained_diff(
        &self,
        previous: PreviousSectionState<'_, Self::Snapshot>,
        _retained: Option<&str>,
    ) -> SectionTransition<Self::Snapshot> {
        self.render_diff(previous)
    }

    /// Whether the section contributes comparison state to persisted rollouts.
    fn should_persist(&self) -> bool {
        true
    }

    fn matches_legacy_fragment(_role: &str, _text: &str) -> bool {
        false
    }

    /// Recognizes legacy fragments whose identity depends on this section's current value.
    fn matches_current_legacy_fragment(&self, role: &str, text: &str) -> bool {
        Self::matches_legacy_fragment(role, text)
    }

    /// Whether retained history must still contain this section's rendered fragment.
    fn has_retained_fragment_matcher() -> bool {
        false
    }

    /// Whether this instance requires its rendered fragment to survive in history.
    fn has_current_retained_fragment_matcher(&self) -> bool {
        Self::has_retained_fragment_matcher()
    }

    /// Recognizes this section's rendered fragment in retained model history.
    fn matches_retained_fragment(_role: &str, _text: &str) -> bool {
        false
    }

    /// Returns an optional snapshot update and ordered model-context updates.
    /// A missing snapshot leaves the stored comparison state unchanged.
    fn render_diff(
        &self,
        previous: PreviousSectionState<'_, Self::Snapshot>,
    ) -> SectionTransition<Self::Snapshot>;
}

/// Stable fingerprint of model-visible world-state content.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(transparent)]
pub(crate) struct WorldStateHash(String);

impl WorldStateHash {
    fn from_text(text: &str) -> Self {
        Self(format!("{:x}", Sha1::digest(text.as_bytes())))
    }

    pub(crate) fn from_json(value: &Value) -> Self {
        let mut value = value.clone();
        value.sort_all_objects();
        Self::from_text(&value.to_string())
    }

    pub(crate) fn from_fragment(fragment: &(impl ContextualUserFragment + ?Sized)) -> Self {
        let mut hasher = Sha1::new();
        match fragment.render() {
            ContentItem::InputText { text } => {
                hasher.update(b"codex-world-state-fragment-v1\0");
                hash_component(&mut hasher, fragment.role());
                hash_component(&mut hasher, &text);
            }
            content => {
                let content = serde_json::to_vec(&content)
                    .unwrap_or_else(|_| unreachable!("ContentItem always serializes"));
                hasher.update(b"codex-world-state-fragment-v2\0");
                hash_component(&mut hasher, fragment.role());
                hasher.update((content.len() as u64).to_be_bytes());
                hasher.update(content);
            }
        }
        Self(format!("{:x}", hasher.finalize()))
    }
}

fn hash_component(hasher: &mut Sha1, value: &str) {
    let value = value.replace("\r\n", "\n");
    hasher.update((value.len() as u64).to_be_bytes());
    hasher.update(value.as_bytes());
}

/// Live model-visible state, keyed by the same stable section IDs used in rollouts.
#[derive(Default)]
pub(crate) struct WorldState {
    pub(crate) host_roster_reader: Option<Arc<dyn AgentSessionReader>>,
    sections: IndexMap<&'static str, Box<dyn ErasedWorldStateSection>>,
    pub(crate) with_input: bool,
    pub(crate) deferred: Option<DeferredWorldState>,
    pub(crate) client: Option<SubmittedAdditionalContext>,
    client_transition: Option<additional_context::ClientTransition>,
    input_step: Option<Arc<WorldState>>,
    // Initialized only when the step leaves an environment update for input.
    input_roster: std::sync::OnceLock<Option<String>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ContextDelivery {
    Replace,
    Superseded,
    Reselect,
}

type DeferredValues = BTreeMap<String, Arc<str>>;

/// A new step replaces its values without losing the last delivered input, and vice versa.
#[derive(Clone, Default)]
pub(crate) struct DeferredWorldState {
    input: BTreeSet<String>,
    source: SubmittedAdditionalContext,
    step: DeferredValues,
}

impl DeferredWorldState {
    fn current(turn: &TurnContext) -> Option<Self> {
        turn.config
            .features
            .enabled(Feature::AdditionalContextGetter)
            .then(|| {
                turn.extension_data
                    .get::<Self>()
                    .as_deref()
                    .cloned()
                    .unwrap_or_default()
            })
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.input.is_empty() && self.step.is_empty()
    }

    pub(crate) fn get(&self, key: &str) -> Option<Arc<str>> {
        self.step.get(key).cloned().or_else(|| {
            if !self.input.contains(key) {
                return None;
            }
            self.source
                .entries
                .get(key)
                .map(|entry| Arc::from(entry.value.as_str()))
        })
    }

    fn index(&self, turn: &TurnContext) -> Option<(String, AdditionalContextEntry)> {
        if self.is_empty() {
            return None;
        }
        let keys = self
            .input
            .iter()
            .chain(self.step.keys())
            .collect::<BTreeSet<_>>();
        let mut index =
            serde_json::json!({ "getter": get_additional_context::FUNCTION, "keys": keys });
        // A key can move between eager and deferred delivery when only its size
        // or the route changed. Preserve the visible identity without changing
        // lookup keys or repeating ordinary names.
        if turn.config.features.enabled(Feature::UntrustedAsToolOutput) {
            let mut aliases = BTreeMap::new();
            for key in &self.input {
                let name = additional_context::output_name(key, &self.source.entries[key]);
                if name != *key {
                    aliases.insert(key, name);
                }
            }
            if !aliases.is_empty() {
                index["agent_output_names"] = serde_json::json!(aliases);
            }
        }
        // A steer can invalidate an earlier read without changing the list of keys.
        let revision = self.source.index_revision();
        if revision != 0 {
            index["revision"] = revision.into();
        }
        Some((
            DeferredWorldStateKeys::ID.to_owned(),
            AdditionalContextEntry::new(index.to_string(), AdditionalContextKind::Untrusted),
        ))
    }

    fn index_state(
        &self,
        turn: &TurnContext,
        model: &ModelInfo,
        ids: &ThreadContextIds,
    ) -> Option<WorldState> {
        let mut state = WorldState::default();
        // Validate the final escaped bytes before either renderer can truncate them.
        let index = self.index(turn);
        let bytes = index.as_ref().map_or(0, |(_, entry)| entry.value.len());
        if !additional_context::index_fits(turn, model, bytes) {
            return None;
        }
        let index = index.into_iter().collect();
        state.add_section(DeferredWorldStateKeys::Update(WorldState::render_eager(
            turn, ids, &index,
        )));
        Some(state)
    }
}

fn should_defer_key(model: &ModelInfo, key: &str, can_defer: bool) -> bool {
    can_defer
        && !model
            .injected_additional_context_keys
            .as_ref()
            .is_some_and(|keys| keys.iter().any(|listed| listed == key))
}

const INPUT_SECTIONS: [&str; 2] = [AdditionalContextState::ID, DeferredWorldStateKeys::ID];
pub(crate) const DEFERRED_VALUES: &str = "deferred_world_state_values";

/// Comparison state and private recovery data for the active input.
#[derive(Clone, Default, PartialEq, Serialize, serde::Deserialize)]
#[serde(transparent)]
pub(crate) struct WorldStateSnapshot {
    // Cloning a baseline must not copy large, unchanged client values on every step.
    sections: BTreeMap<String, Arc<Value>>,
    // Rendering may need a refresh while persistence still needs the exact prior state.
    #[serde(skip)]
    invalidated_sections: BTreeSet<String>,
}

impl fmt::Debug for WorldStateSnapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WorldStateSnapshot")
            .field("sections", &self.comparison_state())
            .field("invalidated_sections", &self.invalidated_sections)
            .finish()
    }
}

impl From<&Map<String, Value>> for WorldStateSnapshot {
    fn from(state: &Map<String, Value>) -> Self {
        Self {
            sections: state
                .iter()
                .map(|(key, value)| (key.clone(), Arc::new(value.clone())))
                .collect(),
            invalidated_sections: BTreeSet::new(),
        }
    }
}

impl WorldStateSnapshot {
    pub(crate) fn has_input_context(&self) -> bool {
        INPUT_SECTIONS.iter().any(|id| self.section(id).is_some())
            || self.section(DEFERRED_VALUES).is_some()
    }

    /// Only delivered client input survives the turn. Old turn-scoped checkpoints
    /// have no client field and cannot be promoted on resume.
    pub(crate) fn record_client_values(
        &mut self,
        thread_id: ThreadId,
        client: &SubmittedAdditionalContext,
    ) {
        if client.entries.is_empty() {
            self.remove_section(DEFERRED_VALUES);
        } else if !self.section(DEFERRED_VALUES).is_some_and(|saved| {
            saved["thread_id"] == thread_id.to_string()
                && saved["client"]["revision"] == client.revision
        }) {
            self.insert_section(
                DEFERRED_VALUES,
                serde_json::json!({ "thread_id": thread_id, "client": client }),
            );
        }
    }

    pub(crate) fn client_values(&self, thread_id: ThreadId) -> Option<SubmittedAdditionalContext> {
        let saved = self.section(DEFERRED_VALUES)?;
        if saved["thread_id"] != thread_id.to_string() {
            return None;
        }
        SubmittedAdditionalContext::deserialize(&saved["client"]).ok()
    }

    /// Extension contributors and Guardian forks only receive comparison state.
    pub(crate) fn comparison_state(&self) -> Map<String, Value> {
        self.sections
            .iter()
            .filter(|(id, _)| id.as_str() != DEFERRED_VALUES)
            .map(|(id, value)| (id.clone(), value.as_ref().clone()))
            .collect()
    }

    pub(crate) fn remove_section(&mut self, id: &str) {
        self.sections.remove(id);
        self.invalidated_sections.remove(id);
    }

    pub(crate) fn invalidate_section(&mut self, id: &str) {
        self.invalidated_sections.insert(id.to_string());
    }

    pub(crate) fn into_object(self) -> Map<String, Value> {
        self.sections
            .into_iter()
            .map(|(id, value)| (id, Arc::unwrap_or_clone(value)))
            .collect()
    }

    pub(crate) fn section(&self, id: &str) -> Option<&Value> {
        if self.invalidated_sections.contains(id) {
            return None;
        }
        let snapshot = self.sections.get(id)?.as_ref();
        if id == PluginsInstructionsState::ID
            && snapshot == &Value::Bool(false)
            && let Some(retired) = self
                .sections
                .get(plugins_instructions::RETIRED_CHECKPOINT_ID)
            && plugins_instructions::is_retired_checkpoint(retired)
        {
            return Some(retired);
        }
        Some(snapshot)
    }

    fn insert_section(&mut self, id: &str, mut snapshot: Value) {
        if id == PluginsInstructionsState::ID
            && plugins_instructions::is_retired_checkpoint(&snapshot)
        {
            // Keep the original section readable by clients whose snapshot type is bool.
            self.sections.insert(
                plugins_instructions::RETIRED_CHECKPOINT_ID.to_string(),
                Arc::new(snapshot),
            );
            snapshot = Value::Bool(false);
        }
        self.sections.insert(id.to_string(), Arc::new(snapshot));
    }

    /// Returns the RFC 7386 merge patch that advances `previous` to `self`.
    pub(crate) fn merge_patch_from(&self, previous: &Self) -> Option<Map<String, Value>> {
        let mut patch = Map::new();
        // Emit removals first to preserve insertion-ordered JSON patch output.
        for key in previous.sections.keys() {
            if !self.sections.contains_key(key) {
                patch.insert(key.clone(), Value::Null);
            }
        }
        for (key, current) in &self.sections {
            if let Some(previous) = previous.sections.get(key) {
                if !Arc::ptr_eq(previous, current)
                    && let Some(value) = create_merge_patch(previous, current)
                {
                    patch.insert(key.clone(), value);
                }
            } else {
                patch.insert(key.clone(), current.as_ref().clone());
            }
        }
        (!patch.is_empty()).then_some(patch)
    }

    pub(crate) fn apply_merge_patch(&mut self, patch: &Map<String, Value>) {
        // Borrow existing keys; only newly inserted sections need owned keys.
        for (key, value) in patch {
            self.invalidated_sections.remove(key);
            if value.is_null() {
                self.sections.remove(key);
            } else if let Some(current) = self.sections.get_mut(key) {
                apply_merge_patch_value(Arc::make_mut(current), value);
            } else {
                let mut current = Value::Null;
                apply_merge_patch_value(&mut current, value);
                self.sections.insert(key.clone(), Arc::new(current));
            }
        }
    }
}

impl fmt::Debug for WorldState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WorldState")
            .field("section_count", &self.sections.len())
            .finish()
    }
}

enum RenderScope {
    FullContext,
    HistoryDiff,
}

impl WorldState {
    async fn read_roster(reader: &dyn AgentSessionReader) -> Option<String> {
        match reader.children().await {
            Ok(children) => {
                let roster = format_agent_paths(children.into_iter().map(|agent| agent.path));
                (!roster.is_empty()).then_some(roster)
            }
            Err(_) => {
                tracing::warn!("failed to read host agent roster for prompt context");
                None
            }
        }
    }

    /// Finish the host read while the initial prompt is still parked for recovery.
    pub(crate) async fn prepare_input_roster(&mut self) {
        if let Some(roster) = self.input_roster.get_mut()
            && let Some(reader) = &self.host_roster_reader
        {
            *roster = Self::read_roster(reader.as_ref()).await;
        }
    }

    /// Attach the host roster before discarding empty environment updates.
    pub(crate) async fn resolve_host_roster(&self, updates: &mut Vec<WorldStateUpdate>) {
        if let Some(environment) = updates
            .iter_mut()
            .find_map(|update| match &mut update.content {
                WorldStateUpdateContent::Environment(environment) => Some(environment),
                WorldStateUpdateContent::Fragment(_) | WorldStateUpdateContent::Item(_) => None,
            })
        {
            if let Some(reader) = &self.host_roster_reader {
                environment.subagents = Self::read_roster(reader.as_ref()).await;
            } else if let Some(roster) = self
                .input_step
                .as_ref()
                .and_then(|step| step.input_roster.get())
            {
                environment.subagents.clone_from(roster);
            }
        }
        updates.retain(|update| match &update.content {
            WorldStateUpdateContent::Environment(environment) => !environment.is_empty(),
            WorldStateUpdateContent::Fragment(_) | WorldStateUpdateContent::Item(_) => true,
        });
    }

    pub(crate) fn window_prefix_ids(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.sections
            .iter()
            .filter_map(|(id, section)| section.is_window_prefix().then_some(*id))
    }

    pub(crate) fn full_context_excluded_section_ids(
        &self,
    ) -> impl Iterator<Item = &'static str> + '_ {
        self.sections
            .iter()
            .filter_map(|(id, section)| (!section.include_in_full_context()).then_some(*id))
    }

    pub(crate) fn add_section<S: WorldStateSection>(&mut self, section: S) {
        let id = S::ID;
        assert!(
            id != plugins_instructions::RETIRED_CHECKPOINT_ID && !self.sections.contains_key(id),
            "duplicate world-state section ID: {id}"
        );
        self.sections.insert(id, Box::new(section));
    }

    pub(crate) fn add_extension_section(&mut self, section: WorldStateSectionContribution) {
        let id = section.id();
        assert!(
            !matches!(
                id,
                plugins_instructions::RETIRED_CHECKPOINT_ID | DEFERRED_VALUES
            ) && !self.sections.contains_key(id),
            "duplicate world-state section ID: {id}"
        );
        let section = Box::new(ExtensionWorldStateSection(section));
        if id == "host_skills"
            && let Some(index) = self.sections.get_index_of(PermissionsState::ID)
        {
            self.sections.shift_insert(index, id, section);
        } else {
            self.sections.insert(id, section);
        }
    }

    pub(crate) async fn defer_unlisted(&mut self, turn: &TurnContext, model: &ModelInfo) {
        let sections = self
            .sections
            .extract_if(.., |key, section| {
                should_defer_key(model, key, section.can_defer())
            })
            .collect::<Vec<_>>();
        // No step values to refresh: keep the delivered map shared across samples.
        if sections.is_empty()
            && turn
                .extension_data
                .get::<DeferredWorldState>()
                .is_none_or(|state| state.step.is_empty())
        {
            return;
        }
        let Some(mut deferred) = DeferredWorldState::current(turn) else {
            return;
        };
        deferred.step.clear();
        for (key, section) in sections {
            // The getter needs the full value even when this step has no diff.
            let (_, mut updates) =
                section.render_diff(PreviousSectionState::Absent, /*retained*/ None);
            self.resolve_host_roster(&mut updates).await;
            if updates.is_empty() {
                continue;
            }
            let value = updates
                .into_iter()
                .map(|update| match update.content.into_fragment() {
                    Ok(fragment) => match fragment.render() {
                        ContentItem::InputText { text } => text,
                        content => serde_json::json!(content).to_string(),
                    },
                    Err(item) => serde_json::json!(item).to_string(),
                })
                .collect::<Vec<_>>()
                .join("\n");
            deferred.step.insert(key.to_owned(), value.into());
        }
        self.deferred = Some(deferred);
    }

    /// Drop inherited pins and the source checkpoint together. Historical
    /// messages stay intact, but a fork without a transfer has no active map.
    pub(crate) fn retire_inherited_input() -> Self {
        Self {
            client: Some(SubmittedAdditionalContext::default()),
            client_transition: Some(additional_context::ClientTransition::Clear),
            ..Self::default()
        }
    }

    pub(crate) fn input_state(
        task_source: Option<&str>,
        turn: &TurnContext,
        model: &ModelInfo,
        mut input: SubmittedAdditionalContext,
        previous: Option<&SubmittedAdditionalContext>,
        ids: &ThreadContextIds,
        delivery: ContextDelivery,
    ) -> Self {
        let current = turn.extension_data.get::<DeferredWorldState>();
        let mut deferred = current.as_deref().cloned();
        let mut eager = BTreeMap::new();
        // Spend a bounded allowance on small untrusted entries in stable map order.
        // Mandatory and catalog-selected keys never compete for this budget.
        const SMALL_ENTRY_BYTES: usize = 512;
        const EAGER_BUDGET_BYTES: usize = 2048;
        let mut remaining = EAGER_BUDGET_BYTES;
        let mut volume = AdditionalContextVolume::default();
        let mut collision = false;
        let mut unchanged_index = previous;
        if let Some(state) = &mut deferred {
            state.input.clear();
        }
        for (key, entry) in input.entries.iter() {
            let can_defer = entry.kind == AdditionalContextKind::Untrusted
                && Some(key.as_str()) != task_source
                && !matches!(key.as_str(), "automation_run" | "goal_objective");
            let eligible = should_defer_key(model, key, can_defer);
            if eligible {
                volume.eligible_count += 1;
                volume.eligible_bytes += entry.value.len();
            }
            if let Some(state) = &mut deferred {
                collision |= additional_context::shadows_index(turn, key, entry);
                // Estimate the envelope plus both tag names or the explicit tool
                // name. This is a selection heuristic, not a wire/token limit.
                let cost = 64
                    + 2 * key.len()
                    + entry.name.as_ref().map_or(0, String::len)
                    + entry.value.len();
                if eligible && cost > remaining.min(SMALL_ENTRY_BYTES) {
                    volume.deferred_count += 1;
                    volume.deferred_bytes += entry.value.len();
                    if let Some(prior) = unchanged_index
                        && prior.revision != input.revision
                        && prior
                            .entries
                            .get(key)
                            .is_some_and(|old| old.value != entry.value)
                    {
                        unchanged_index = None;
                    }
                    state.input.insert(key.clone());
                } else {
                    if eligible {
                        remaining -= cost;
                    }
                    eager.insert(key.clone(), entry.clone());
                }
            }
        }
        if let Some(state) = &mut deferred {
            // Key and alias changes already change the rendered index. Only
            // invalidate earlier reads when a deferred value actually changes.
            if let Some(prior) = unchanged_index {
                input.index_revision = Some(prior.index_revision());
            }
            state.source = input.clone();
        }
        let (mut state, entries) = if let Some(deferred) = deferred
            && delivery != ContextDelivery::Superseded
            && !collision
            && let Some(state) = deferred.index_state(turn, model, ids)
        {
            turn.extension_data.insert(deferred);
            (state, &eager)
        } else {
            volume.deferred_count = 0;
            volume.deferred_bytes = 0;
            // A bad index is local to this submission, not a loss of capability.
            if current.is_some() {
                turn.extension_data.insert(DeferredWorldState::default());
            }
            let mut state = Self::default();
            state.add_section(DeferredWorldStateKeys::Update(Self::render_eager(
                turn,
                ids,
                &BTreeMap::new(),
            )));
            (state, input.entries.as_ref())
        };
        if delivery != ContextDelivery::Reselect {
            volume.record();
            state.note_client_transition(previous, &input);
        }
        // A reselected view replaces the pinned IDs too. Historical copies
        // remain readable but are not carried through compaction as active.
        state.add_section(Self::render_eager(turn, ids, entries));
        state.client = Some(input);
        state
    }

    fn render_eager(
        turn: &TurnContext,
        ids: &ThreadContextIds,
        entries: &BTreeMap<String, AdditionalContextEntry>,
    ) -> AdditionalContextState {
        AdditionalContextState::new(
            entries,
            turn.config.features.enabled(Feature::UntrustedAsToolOutput),
            &turn.session_telemetry,
            ids,
        )
    }

    /// Renders restorable sections as new, preserving update order and placement.
    pub(crate) async fn render_full_with_host_roster(
        &self,
    ) -> (WorldStateSnapshot, Vec<WorldStateUpdate>) {
        let (snapshot, mut updates) = self.render_full();
        self.resolve_host_roster(&mut updates).await;
        (snapshot, updates)
    }

    pub(crate) fn with_input_step(mut self, step: Option<Arc<Self>>) -> Self {
        self.input_step = step;
        self
    }

    /// Input renders its own additional context first, then borrows the user
    /// instructions and environment from the complete step used for compaction.
    fn sections(&self) -> impl Iterator<Item = (&'static str, &dyn ErasedWorldStateSection)> {
        let contextual = self.input_step.iter().flat_map(|step| {
            [AgentsMdState::ID, EnvironmentsState::ID]
                .into_iter()
                .filter_map(move |id| step.sections.get_key_value(id))
        });
        self.sections
            .iter()
            .chain(contextual)
            .map(|(id, section)| (*id, section.as_ref()))
    }

    pub(crate) fn render_section<'a, S: WorldStateSection>(
        section: S,
        previous: Option<&WorldStateSnapshot>,
        items: impl IntoIterator<Item = &'a ResponseItem, IntoIter: DoubleEndedIterator> + Clone,
    ) -> (WorldStateSnapshot, Vec<WorldStateUpdate>) {
        let mut state = Self::default();
        state.add_section(section);
        state.render_input(previous, items)
    }

    pub(crate) fn render_input<'a>(
        &self,
        previous: Option<&WorldStateSnapshot>,
        items: impl IntoIterator<Item = &'a ResponseItem, IntoIter: DoubleEndedIterator> + Clone,
    ) -> (WorldStateSnapshot, Vec<WorldStateUpdate>) {
        // An oversized or ambiguous delta resets only client delivery. Reissue
        // surviving values and the index, not unrelated step sections.
        let mut baseline = previous.cloned().unwrap_or_default();
        if matches!(
            self.client_transition,
            Some(
                additional_context::ClientTransition::Clear
                    | additional_context::ClientTransition::Reset
            )
        ) {
            for id in INPUT_SECTIONS {
                baseline.remove_section(id);
            }
        }
        let (current, mut updates) = self.render_history_diff(Some(&baseline), items);
        if let Some(transition) = &self.client_transition {
            updates.insert(0, transition.update());
        }
        for (id, _) in self.sections() {
            baseline.remove_section(id);
        }
        baseline.sections.extend(current.sections);
        (baseline, updates)
    }

    pub(crate) fn render_full(&self) -> (WorldStateSnapshot, Vec<WorldStateUpdate>) {
        self.render_with(RenderScope::FullContext, /*stored*/ None, |_, _| {
            (PreviousSectionState::Absent, None)
        })
    }

    /// Falls back to retained model history when no exact persisted snapshot is available.
    pub(crate) fn render_history_diff<'a>(
        &self,
        previous: Option<&WorldStateSnapshot>,
        items: impl IntoIterator<Item = &'a ResponseItem, IntoIter: DoubleEndedIterator> + Clone,
    ) -> (WorldStateSnapshot, Vec<WorldStateUpdate>) {
        self.render_with(RenderScope::HistoryDiff, previous, |id, section| {
            let stored = previous.and_then(|previous| previous.section(id));
            if let Some(stored) = stored
                && !section.has_retained_fragment_matcher()
            {
                return (PreviousSectionState::Known(stored), None);
            }
            let matches = |role: &str, text: &str| {
                if stored.is_some() {
                    section.matches_retained_fragment(role, text)
                } else {
                    section.matches_legacy_fragment(role, text)
                }
            };
            let mut fragments = items
                .clone()
                .into_iter()
                .filter_map(|item| match item {
                    ResponseItem::Message { role, content, .. } => Some((role, content)),
                    _ => None,
                })
                .flat_map(|(role, content)| {
                    content.iter().filter_map(move |item| match item {
                        ContentItem::InputText { text } if matches(role, text) => {
                            Some(text.as_str())
                        }
                        _ => None,
                    })
                });
            let retained = if section.needs_latest_fragment() {
                fragments.next_back()
            } else {
                fragments.next()
            };
            let state = match (stored, retained) {
                (_, None) => PreviousSectionState::Absent,
                (None, Some(_)) => PreviousSectionState::Unknown,
                (Some(stored), Some(_)) => PreviousSectionState::Known(stored),
            };
            (state, retained)
        })
    }

    fn render_with<'a>(
        &self,
        scope: RenderScope,
        stored: Option<&WorldStateSnapshot>,
        mut previous: impl FnMut(
            &str,
            &dyn ErasedWorldStateSection,
        ) -> (PreviousSectionState<'a, Value>, Option<&'a str>),
    ) -> (WorldStateSnapshot, Vec<WorldStateUpdate>) {
        let mut snapshot = WorldStateSnapshot::default();
        let mut updates = Vec::new();
        let mut group_environment = false;
        for (id, section) in self.sections() {
            if matches!(scope, RenderScope::FullContext) && !section.include_in_full_context() {
                continue;
            }
            let (prior, retained) = previous(id, section);
            let (section_snapshot, section_updates) = section.render_diff(prior, retained);
            // Only move the environment when it shares a message with new instructions.
            if self.with_input && id == AgentsMdState::ID && !section_updates.is_empty() {
                group_environment = true;
            }
            let (section_snapshot, section_updates) =
                if group_environment && matches!(id, AgentsMdState::ID | EnvironmentsState::ID) {
                    if id == EnvironmentsState::ID
                        && !section_updates.is_empty()
                        && self.host_roster_reader.is_some()
                    {
                        self.input_roster.get_or_init(|| None);
                    }
                    (None, Vec::new())
                } else {
                    (section_snapshot, section_updates)
                };
            // A skipped snapshot retains stored state even if history required a fresh render.
            let section_snapshot = section_snapshot
                .or_else(|| stored.and_then(|snapshot| snapshot.section(id)).cloned());
            if let Some(section_snapshot) = section_snapshot
                && !section_snapshot.is_null()
            {
                snapshot.insert_section(id, section_snapshot);
            }
            // Full context renders the window IDs together with notes after allocating the
            // new window. Keep the snapshot here so the next step sees that it was announced.
            if matches!(scope, RenderScope::FullContext) && id == TokenBudgetContext::ID {
                continue;
            }
            updates.extend(section_updates);
        }
        (snapshot, updates)
    }
}

fn remove_null_object_fields(value: &mut Value) {
    // RFC 7386 reserves object-valued nulls for deletion, but arrays are replaced whole.
    match value {
        Value::Object(values) => {
            values.retain(|_, value| !value.is_null());
            values.values_mut().for_each(remove_null_object_fields);
        }
        Value::Array(_) => {}
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {}
    }
}

fn create_merge_patch(previous: &Value, current: &Value) -> Option<Value> {
    if previous == current {
        return None;
    }

    let Value::Object(current) = current else {
        return Some(current.clone());
    };
    let previous = previous.as_object();
    let mut patch = Map::new();

    if let Some(previous) = previous {
        for key in previous.keys() {
            if !current.contains_key(key) {
                patch.insert(key.clone(), Value::Null);
            }
        }
    }

    for (key, current_value) in current {
        let Some(previous_value) = previous.and_then(|previous| previous.get(key)) else {
            patch.insert(key.clone(), current_value.clone());
            continue;
        };
        if let Some(value_patch) = create_merge_patch(previous_value, current_value) {
            patch.insert(key.clone(), value_patch);
        }
    }

    Some(Value::Object(patch))
}

fn apply_merge_patch_value(target: &mut Value, patch: &Value) {
    // Nested patches can replace objects with scalars or arrays.
    let Value::Object(patch) = patch else {
        target.clone_from(patch);
        return;
    };
    // RFC 7386 replaces non-object values with an object before merging.
    if !target.is_object() {
        *target = Value::Object(Map::new());
    }
    if let Value::Object(target) = target {
        for (key, value) in patch {
            if value.is_null() {
                target.remove(key);
            } else if let Some(current) = target.get_mut(key) {
                apply_merge_patch_value(current, value);
            } else {
                let mut current = Value::Null;
                apply_merge_patch_value(&mut current, value);
                target.insert(key.clone(), current);
            }
        }
    }
}

#[cfg(test)]
#[path = "world_state_tests.rs"]
mod tests;
