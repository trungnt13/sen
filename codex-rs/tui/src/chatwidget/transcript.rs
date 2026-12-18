//! Transcript and active-cell bookkeeping for `ChatWidget`.

use super::HistoryCell;
use super::HistoryRenderMode;
use super::WebSearchCell;
use std::cell::Cell;

/// Identifies the render state that determines an active cell's viewport height.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct ActiveCellLayoutCacheKey {
    pub(super) cell_identity: usize,
    pub(super) revision: u64,
    pub(super) width: u16,
    pub(super) render_mode: HistoryRenderMode,
    pub(super) syntax_theme_revision: u64,
}

/// Retains the active cell's semantic and actual wrapped heights independently.
///
/// History cells may override their desired height, so it cannot be substituted for the rendered
/// row count used to keep overflowing content anchored to the bottom of the viewport.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct ActiveCellLayoutCache {
    pub(super) key: ActiveCellLayoutCacheKey,
    pub(super) desired_height: Option<u16>,
    pub(super) rendered_height: Option<usize>,
}

/// Completion status and reply order within a turn. Live prompts have no reply order.
type ReplayedCloudItems = std::collections::HashMap<String, (bool, i64)>;

/// Register the owner at item/started, even when a stream defers rendering the row.
pub(super) struct PendingMcpCall {
    pub(super) turn_id: String,
    pub(super) group: Option<crate::history_cell::ActiveMcpCalls>,
    pub(super) deferred_progress: Option<String>,
}

#[derive(Default)]
pub(super) struct TranscriptState {
    pub(super) active_cell: Option<Box<dyn HistoryCell>>,
    /// Background command rows awaiting an exit, even after turn cleanup or /stop.
    pub(super) pending_command_rows: std::collections::HashSet<String>,
    pub(super) native_calls:
        std::collections::HashMap<String, crate::history_cell::RetainedMcpToolCallCell>,
    /// First-run guidance stays in the live viewport until the conversation starts.
    pub(super) getting_started: Option<crate::history_cell::PlainHistoryCell>,
    /// Shared retained rows for concurrently running dynamic tools, removed on completion.
    pub(super) dynamic_calls:
        std::collections::HashMap<String, crate::history_cell::DynamicToolCallCell>,
    /// Keep a handle to the original rows if another activity displaces a live MCP call.
    pub(super) mcp_calls: std::collections::HashMap<String, PendingMcpCall>,
    /// Monotonic-ish counter used to invalidate transcript overlay caching.
    pub(super) active_cell_revision: u64,
    /// Revision of the folded command header, unchanged by output-only deltas.
    pub(super) folded_command_revision: Option<u64>,
    /// One bounded entry shared by layout and paint across unchanged active-cell frames.
    pub(super) active_cell_layout: Cell<Option<ActiveCellLayoutCache>>,
    /// Markdown of the most recently completed agent message for whole-response copying.
    pub(super) last_agent_markdown: Option<String>,
    /// Original source of that response, before display sanitization, for exact block copying.
    pub(super) last_agent_source: Option<String>,
    pub(super) last_agent_copy_item: Option<(String, String)>,
    pub(super) last_completed_agent_message: Option<(String, String)>,
    /// Cloud replies and committed live prompts, keyed by turn and item ID.
    pub(super) replayed_cloud_text: Option<std::collections::HashMap<String, ReplayedCloudItems>>,
    pub(super) recording_finished_cloud_text: bool,
    /// Turn and item IDs for the agent message currently supplying streamed deltas.
    pub(super) active_streamed_agent_message: Option<(String, String)>,
    /// Turn/item identity and raw source of the latest interleaved stream flush.
    pub(super) last_flushed_agent_message: Option<(String, String)>,
    /// Raw markdown of the most recently completed proposed plan.
    pub(super) latest_proposed_plan_markdown: Option<String>,
    /// Observation order shared by assistant replies and proposed plans.
    pub(super) response_order: i64,
    /// Negative positions for replies prepended by older history pages.
    pub(super) older_response_order: i64,
    pub(super) historical_copy_order: Option<i64>,
    /// Last completed response from this turn, independent of provisional copy text.
    pub(super) committed_turn_response: Option<(i64, String)>,
    /// Whether the current turn emitted a plan update.
    pub(super) saw_plan_update_this_turn: bool,
    /// Whether the current turn emitted a proposed plan item that has not been superseded by a
    /// later steer.
    pub(super) saw_plan_item_this_turn: bool,
    /// Latest `update_plan` checklist task counts for terminal-title rendering.
    pub(super) last_plan_progress: Option<(usize, usize)>,
    /// Incremental buffer for streamed plan content.
    pub(super) plan_delta_buffer: String,
    /// True while a plan item is streaming.
    pub(super) plan_item_active: bool,
}

impl TranscriptState {
    pub(super) fn new(active_cell: Option<Box<dyn HistoryCell>>) -> Self {
        Self {
            active_cell,
            ..Self::default()
        }
    }

    pub(super) fn has_replayed_cloud_text(&self, turn_id: &str, item_id: &str) -> bool {
        self.replayed_cloud_text
            .as_ref()
            .and_then(|turns| turns.get(turn_id))
            .and_then(|items| items.get(item_id))
            .is_some_and(|(finished, _)| *finished)
    }

    pub(super) fn bump_active_cell_revision(&mut self) {
        self.folded_command_revision = None;
        self.bump_output_revision();
    }

    /// Output deltas still invalidate search and full transcripts, not a folded header.
    pub(super) fn bump_output_revision(&mut self) {
        // Wrapping avoids overflow; wraparound would require 2^64 bumps and at
        // worst causes a one-time cache-key collision.
        self.active_cell_revision = self.active_cell_revision.wrapping_add(1);
        self.active_cell_layout.set(None);
    }

    /// Remove the active cell and invalidate its layout before its address can be reused.
    pub(super) fn take_active_cell(&mut self) -> Option<Box<dyn HistoryCell>> {
        let active_cell = self.active_cell.take();
        if active_cell.is_some() {
            self.folded_command_revision = None;
            self.active_cell_layout.set(None);
        }
        active_cell
    }

    pub(super) fn take_active_cell_for_history(&mut self) -> Option<Box<dyn HistoryCell>> {
        // An overlapping tool can displace the live web placeholder. Its completion
        // will insert the actual search, so never commit a second, still-running row.
        self.take_active_cell().filter(|cell| {
            cell.as_any()
                .downcast_ref::<WebSearchCell>()
                .is_none_or(WebSearchCell::is_completed)
        })
    }

    pub(super) fn record_agent_markdown(&mut self, markdown: String, source: String) {
        self.last_agent_markdown =
            Some(crate::markdown_render::followup_labels(&markdown).into_owned());
        self.last_agent_source = Some(source);
        self.last_agent_copy_item = None;
        self.historical_copy_order = None;
        self.committed_turn_response = self
            .last_agent_markdown
            .clone()
            .map(|text| (self.response_order, text));
    }

    pub(super) fn reset_copy_history(&mut self) {
        self.last_agent_markdown = None;
        self.last_agent_source = None;
        self.last_agent_copy_item = None;
        self.historical_copy_order = None;
        self.committed_turn_response = None;
    }

    pub(super) fn reset_turn_flags(&mut self) {
        self.committed_turn_response = None;
        self.last_completed_agent_message = None;
        self.active_streamed_agent_message = None;
        self.last_flushed_agent_message = None;
        self.saw_plan_update_this_turn = false;
        self.saw_plan_item_this_turn = false;
        self.latest_proposed_plan_markdown = None;
        self.plan_delta_buffer.clear();
        self.plan_item_active = false;
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn active_cell_revision_wraps() {
        let mut state = TranscriptState {
            active_cell_revision: u64::MAX,
            ..TranscriptState::default()
        };

        state.bump_active_cell_revision();

        assert_eq!(state.active_cell_revision, 0);
    }
}
