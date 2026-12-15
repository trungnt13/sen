//! Expose live activity identity and local detail rendering to the owned transcript.
//! Canonical cells retain all available data; presentation does not modify tool execution.

use super::*;
use crate::transcript_view::ActivityTranscriptLines;

#[cfg(test)]
#[path = "activity_presentation_tests.rs"]
mod tests;

impl ChatWidget {
    pub(crate) fn active_activity_cell(&self) -> Option<&dyn HistoryCell> {
        self.transcript.active_cell.as_deref()
    }

    pub(crate) fn owned_transcript_key(&self) -> Option<ActiveCellTranscriptKey> {
        let mut key = self.active_cell_transcript_key()?;
        if let Some(revision) = self.transcript.folded_command_revision {
            key.revision = revision;
        }
        Some(key)
    }

    pub(crate) fn sync_owned_transcript_key(
        &mut self,
        view: &crate::transcript_view::TranscriptView,
        expanded: bool,
    ) -> Option<ActiveCellTranscriptKey> {
        if !expanded
            && !view.is_detailed()
            && !view.has_active_interaction()
            && self.local_settings.tui.collapse_tool_calls
            && self.local_settings.transcript_mode.is_owned()
            && self.history_render_mode() == HistoryRenderMode::Rich
            && self
                .active_activity_cell()
                .and_then(|cell| cell.as_any().downcast_ref::<ExecCell>())
                .is_some_and(ExecCell::can_summarize)
        {
            self.transcript
                .folded_command_revision
                .get_or_insert(self.transcript.active_cell_revision);
        } else {
            self.transcript.folded_command_revision = None;
        }
        self.owned_transcript_key()
    }

    /// Render only the chosen activity presentation, before any auxiliary live text.
    pub(crate) fn active_cell_owned_transcript_lines(
        &self,
        width: u16,
        expanded: bool,
    ) -> Option<ActivityTranscriptLines> {
        let active = self.transcript.active_cell.as_deref();
        let mode = self.history_render_mode();
        let has_activity = mode == HistoryRenderMode::Rich
            && active.is_some_and(|cell| !cell.activity_ids().is_empty());
        let summary = active
            .filter(|_| {
                self.local_settings.tui.collapse_tool_calls
                    && self.local_settings.transcript_mode.is_owned()
                    && mode == HistoryRenderMode::Rich
            })
            .and_then(HistoryCell::tool_call_summary);
        let activity = active.map_or_else(Vec::new, |cell| {
            if let Some(summary) = &summary {
                let mut lines = crate::transcript_view::tool_group_summary_lines(
                    summary,
                    width,
                    expanded,
                    self.local_settings
                        .tui
                        .collapse_tool_calls_max_lines
                        .map_or(/*default*/ 1, std::num::NonZeroUsize::get),
                );
                if expanded {
                    lines.extend(cell.compact_hyperlink_lines(width));
                }
                lines
            } else if expanded && has_activity {
                cell.expanded_hyperlink_lines(width)
            } else {
                history_cell::fullscreen_session_lines(cell, width, /*detailed*/ false, mode)
            }
        });
        let disclosure = if summary.is_some() {
            Some(history_cell::ActivityDisclosure::ToolGroup)
        } else {
            active
                .filter(|_| has_activity)
                .and_then(|cell| cell.activity_disclosure(width))
        };
        let mut auxiliary = self.active_auxiliary_lines(width);
        if activity.is_empty() && auxiliary.is_empty() {
            return None;
        }
        if !activity.is_empty() && !auxiliary.is_empty() {
            auxiliary.insert(/*index*/ 0, HyperlinkLine::from(""));
        }
        Some(ActivityTranscriptLines {
            activity,
            auxiliary,
            disclosure,
        })
    }
    pub(crate) fn active_auxiliary_lines(&self, width: u16) -> Vec<HyperlinkLine> {
        let active = self.active_activity_cell();
        let mode = self.history_render_mode();
        self.active_cell_hyperlink_lines_with(width, |cell, width| {
            if active.is_some_and(|active| std::ptr::eq(active, cell)) {
                Vec::new()
            } else {
                history_cell::fullscreen_session_lines(cell, width, /*detailed*/ false, mode)
            }
        })
        .unwrap_or_default()
    }
}
