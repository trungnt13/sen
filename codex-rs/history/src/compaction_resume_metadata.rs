//! Defines resume and audit metadata stored directly on a compaction.

use crate::RolloutItem;
use codex_protocol::ThreadId;
use codex_protocol::dynamic_tools::DynamicToolSpec;
use codex_protocol::items::ContextTransition;
use codex_protocol::openai_models::ReasoningEffort;
use codex_protocol::protocol::MultiAgentVersion;
use codex_protocol::turn_input::CyberAccessProgram;
use codex_protocol::turn_input::TurnAttribution;
use schemars::JsonSchema;
use serde::Deserialize;
use serde::Serialize;
use std::collections::BTreeSet;
use std::sync::Arc;

/// Resume metadata that is not represented by the companion records after a compaction.
///
/// Presence distinguishes compactions that explicitly persisted these values from older
/// compactions that did not.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CompactionResumeMetadata {
    /// Next ordinal in the producing thread's seeded item ID sequence at this checkpoint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_item_ordinal: Option<u64>,
    /// Immutable file references rejected before this checkpoint.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub rejected_audio_file_ids: Arc<BTreeSet<String>>,
    /// Environment limit for the producing thread if the companion settings record is lost.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spawn_environment_grant: Option<SpawnEnvironmentGrant>,
    /// Catalog owned by the producing thread; absent in older checkpoints.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dynamic_tools: Option<Box<DynamicToolsSnapshot>>,
    /// Thread clock floor retained when older history is omitted from resume context.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observation_clock_floor_ms: Option<i64>,
    /// Selected runtime, including when the companion turn context is absent.
    pub multi_agent_version: Option<MultiAgentVersion>,
    /// Turn identity used to admit continuations after cold resume.
    pub last_started_turn_id: Option<String>,
    /// Attribution of the latest regular turn, independent of continuation eligibility.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_attribution: Option<TurnAttribution>,
    pub previous_turn_settings: Option<PreviousTurnSettings>,
    /// Audit classification of the installed transition; not used for reconstruction.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_transition: Option<ContextTransition>,
    /// Cumulative totals including this boundary. Never used for model recovery.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_counts: Option<(ThreadId, crate::ContextCounts)>,
    /// Commits the selected provider and its context checkpoint in one rollout record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_window_settings: Option<ProviderWindowSettings>,
}

/// Fallback selection when the companion thread settings record was not written.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ProviderWindowSettings {
    pub thread_id: ThreadId,
    pub model_provider_id: String,
    pub model: String,
    pub reasoning_effort: Option<ReasoningEffort>,
    pub service_tier: Option<String>,
    /// Only a handoff can validly have no saved native linkage in an existing chat.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub starts_provider_window: bool,
}

/// A fork can contain checkpoints belonging to another thread.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SpawnEnvironmentGrant {
    pub thread_id: ThreadId,
    pub environment_ids: Vec<String>,
}

/// A thread's dynamic-tool catalog, including an empty catalog after a clear.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct DynamicToolsSnapshot {
    pub thread_id: ThreadId,
    pub tools: Vec<DynamicToolSpec>,
}

/// Previous user-turn settings used to reconstruct context changes after resume.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, JsonSchema)]
pub struct PreviousTurnSettings {
    pub model: String,
    /// Historical program for this model; absence must not inherit the next turn's selection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cyber_access_program: Option<CyberAccessProgram>,
    pub comp_hash: Option<String>,
    pub realtime_active: Option<bool>,
}

/// Returns the runtime version stored in a turn context or compaction resume metadata.
pub fn resume_multi_agent_version(item: &RolloutItem) -> Option<MultiAgentVersion> {
    match item {
        RolloutItem::TurnContext(context) => context.multi_agent_version,
        RolloutItem::Compacted(compacted) => compacted
            .resume_metadata
            .as_ref()
            .and_then(|metadata| metadata.multi_agent_version),
        RolloutItem::DynamicToolsUpdated { .. }
        | RolloutItem::SessionMeta(_)
        | RolloutItem::ResponseItem(_)
        | RolloutItem::InterAgentCommunication(_)
        | RolloutItem::InterAgentCommunicationMetadata { .. }
        | RolloutItem::TokenUsageRecord(_)
        | RolloutItem::WorldState(_)
        | RolloutItem::RetainedContext(_)
        | RolloutItem::SecurityRiskScore(_)
        | RolloutItem::RealtimeItem(_)
        | RolloutItem::EventMsg { .. } => None,
    }
}
