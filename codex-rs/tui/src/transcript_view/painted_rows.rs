//! Base paint for the last transcript viewport. Interaction and image placement stay live.

use super::TextLayout;
use ratatui::buffer::Buffer;
use ratatui::buffer::Cell;
use ratatui::layout::Rect;
use ratatui::widgets::Clear;
use ratatui::widgets::Widget;
use std::sync::Arc;
use std::sync::Weak;

pub(super) struct PaintedRows {
    pub(super) area: Rect,
    keys: Vec<(Weak<TextLayout>, usize)>,
    cells: Vec<Cell>,
}

impl PaintedRows {
    pub(super) fn new(area: Rect) -> Self {
        let height = usize::from(area.height);
        Self {
            area,
            keys: Vec::with_capacity(height),
            cells: Vec::with_capacity(height * usize::from(area.width)),
        }
    }

    /// Rows are painted in order, within the viewport checked by the frame's caller.
    pub(super) fn paint(
        &mut self,
        area: Rect,
        target: &mut Buffer,
        layout: &Arc<TextLayout>,
        row: usize,
    ) {
        let screen_row = usize::from(area.y - self.area.y);
        let width = usize::from(area.width);
        let start = target.index_of(area.x, area.y);
        let offset = screen_row * width;
        let cached = offset..offset + width;
        // Weak identity prevents pointer reuse without keeping old layouts alive.
        if self.keys.get(screen_row).is_some_and(|(previous, index)| {
            *index == row && previous.as_ptr() == Arc::as_ptr(layout)
        }) {
            target.content[start..start + width].clone_from_slice(&self.cells[cached]);
            return;
        }

        Clear.render(area, target);
        layout.render(area, target, row);
        let painted = &target.content[start..start + width];
        let key = (Arc::downgrade(layout), row);
        if let Some(previous) = self.keys.get_mut(screen_row) {
            *previous = key;
            self.cells[cached].clone_from_slice(painted);
        } else {
            self.keys.push(key);
            self.cells.extend_from_slice(painted);
        }
    }

    pub(super) fn truncate(&mut self, bottom: u16) {
        let rows = usize::from(bottom - self.area.y);
        self.keys.truncate(rows);
        self.cells.truncate(rows * usize::from(self.area.width));
    }
}
