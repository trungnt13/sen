//! Turn critical-path facts and their nullable analytics fields.
//! Missing capture never becomes a zero-duration measurement.

use serde::Serialize;

/// Reasons a turn's critical path could not be measured.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum IncompleteReason {
    CodeModeUnsupported,
    UnsupportedOperation,
    MissingTurnStart,
    UnattributedReview,
    UnattributedUserWait,
    ForcedTeardown,
    Unclassified,
}

/// Capture coverage for one finalized turn, independent of its completion status.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub enum TurnCriticalPath {
    #[default]
    Disabled,
    Incomplete(Vec<IncompleteReason>),
    Complete(TurnCriticalPathDurations),
}

impl TurnCriticalPath {
    pub fn status(&self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::Incomplete(_) => "incomplete",
            Self::Complete(_) => "complete",
        }
    }

    pub fn durations(&self) -> Option<&TurnCriticalPathDurations> {
        match self {
            Self::Complete(durations) => Some(durations),
            Self::Disabled | Self::Incomplete(_) => None,
        }
    }
}

/// Category totals over the server turn interval, truncated to milliseconds.
/// Inference is the compatibility total of sampling and compaction, not another leaf.
/// Independent truncation can leave the seven leaf categories up to six milliseconds
/// below duration_ms, and sampling_ms + compaction_ms up to one below inference_ms.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct TurnCriticalPathDurations {
    pub duration_ms: u64,
    pub inference_ms: u64,
    pub sampling_ms: u64,
    /// Engine subcomponents of intact sampling intervals; not additional leaf categories.
    pub sampling_engine_ttft_ms: Option<u64>,
    pub sampling_engine_generation_ms: Option<u64>,
    pub compaction_ms: u64,
    pub auto_review_ms: u64,
    /// Portion of auto_review_ms outside observed Guardian turn execution; not additive.
    pub auto_review_overhead_ms: Option<u64>,
    pub user_wait_ms: u64,
    pub tools_ms: u64,
    pub overhead_ms: u64,
    pub unknown_ms: u64,
}
