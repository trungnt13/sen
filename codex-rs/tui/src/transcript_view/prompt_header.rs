//! Keep the prompt associated with the first visible answer in a presentation-only top row.
//! The header is never transcript content, so copying, searching and exporting stay exact.
//! A header that yields at a turn boundary stays hidden while that viewport and top row are held.

use super::*;
use crate::history_cell::UserHistoryCell;
use crate::history_cell::sanitize_user_text;
use crate::line_truncation::truncate_line_with_ellipsis_if_overflow;

/// Remember only a header canceled at a turn boundary, not a missing preceding prompt.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct SuppressedHeader {
    pub(super) viewport: Rect,
    pub(super) key: EntryKey,
    pub(super) row: usize,
}

pub(super) fn is_boundary(cell: &dyn HistoryCell, detailed: bool) -> bool {
    (!detailed && cell.as_any().is::<crate::history_cell::ClearScreenHeader>())
        || cell
            .as_any()
            .downcast_ref::<UserHistoryCell>()
            .is_some_and(UserHistoryCell::has_visible_content)
}

impl TranscriptView {
    pub(super) fn prompt_header_line(
        &self,
        cells: &[Arc<dyn HistoryCell>],
        first: usize,
        width: u16,
    ) -> Option<(Line<'static>, EntryKey)> {
        if width < 16 {
            return None;
        }
        // A prompt can be thousands of hidden calls above the viewport. Only
        // canonical rich history shares the turn index; held snapshots can differ.
        let index = if self.groups_turns() && self.snapshot().is_none() {
            self.prompt_boundary(cells, first)?
        } else {
            cells[..first.saturating_add(1).min(cells.len())]
                .iter()
                .rposition(|cell| is_boundary(cell.as_ref(), self.detailed))?
        };
        if first == index {
            return None;
        }
        let cell = &cells[index];
        let prompt = cell.as_any().downcast_ref::<UserHistoryCell>()?;
        Some((format_prompt(prompt, width), EntryKey::cell(cell)))
    }
}

fn format_prompt(prompt: &UserHistoryCell, width: u16) -> Line<'static> {
    // Bound work even for pasted multi-megabyte prompts; sanitize before painting controls.
    let prefix: String = prompt.message.chars().take(/*n*/ 512).collect();
    let message = sanitize_user_text(prefix.into())
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let message = if message.is_empty() {
        "[attachments]".to_owned()
    } else {
        message
    };
    truncate_line_with_ellipsis_if_overflow(
        Line::from(vec![
            if prompt.is_spoken() {
                "› ".red().bold()
            } else {
                "› ".bold().dim()
            },
            message.into(),
        ])
        .style(crate::style::history_prompt_style()),
        usize::from(width.saturating_sub(1)),
    )
}

#[cfg(test)]
#[path = "prompt_header_tests.rs"]
mod tests;
