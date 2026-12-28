//! Compatibility facade for diagnostic rollout traces.
//!
//! SEN does not write or replay these bundles. Canonical session rollouts are separate.

use std::path::Path;

mod code_cell;
mod compaction;
mod inference;
mod mcp;
mod model;
mod payload;
mod raw_event;
mod shard;
mod thread;
mod tool_dispatch;
mod writer;

const TRACE_BUNDLES_UNSUPPORTED: &str = "diagnostic rollout trace bundles are not supported in SEN";

/// Conventional file name for the consumer-facing reduced trace.
pub const REDUCED_STATE_FILE_NAME: &str = "state.json";
pub use code_cell::CodeCellTraceContext;
pub use compaction::CompactionCheckpointTracePayload;
pub use compaction::CompactionTraceAttempt;
pub use compaction::CompactionTraceContext;
pub use inference::InferenceTraceAttempt;
pub use inference::InferenceTraceContext;
pub use inference::serialize_trace_items;
pub use mcp::McpCallTraceContext;
pub use model::*;
pub use payload::PayloadCapture;
pub use payload::RawPayloadId;
pub use payload::RawPayloadKind;
pub use payload::RawPayloadRef;
pub use raw_event::RawEventSeq;
pub use raw_event::RawToolCallRequester;
pub use raw_event::RawTraceEvent;
pub use raw_event::RawTraceEventContext;
pub use raw_event::RawTraceEventPayload;
pub use shard::PayloadReader;
pub use thread::AgentResultTracePayload;
pub use thread::CODEX_ROLLOUT_TRACE_ROOT_ENV;
pub use thread::ThreadStartedTraceMetadata;
pub use thread::ThreadTraceContext;
pub use tool_dispatch::ToolDispatchInvocation;
pub use tool_dispatch::ToolDispatchPayload;
pub use tool_dispatch::ToolDispatchRequester;
pub use tool_dispatch::ToolDispatchResult;
pub use tool_dispatch::ToolDispatchTraceContext;
pub use writer::TraceCaptureLimits;
pub use writer::TraceWriter;

/// Returns an unsupported error without reading the bundle.
pub fn replay_bundle(_bundle_dir: impl AsRef<Path>) -> anyhow::Result<RolloutTrace> {
    anyhow::bail!(TRACE_BUNDLES_UNSUPPORTED)
}
