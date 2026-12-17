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
    keys: Vec<Option<(Weak<TextLayout>, usize)>>,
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
        if self
            .keys
            .get(screen_row)
            .and_then(Option::as_ref)
            .is_some_and(|(previous, index)| {
                *index == row && previous.as_ptr() == Arc::as_ptr(layout)
            })
        {
            target.content[start..start + width].clone_from_slice(&self.cells[cached]);
            return;
        }

        Clear.render(area, target);
        layout.render(area, target, row);
        let painted = &target.content[start..start + width];
        if screen_row >= self.keys.len() {
            self.keys.resize(screen_row + 1, None);
            self.cells.resize(offset + width, Cell::EMPTY);
        }
        // OSC 8 destinations can be repeated in every linked cell. Do not retain
        // arbitrary symbol bytes on top of the geometry-bounded cell storage.
        const MAX_SYMBOL_BYTES_PER_COLUMN: usize = 32;
        let symbol_bytes = painted
            .iter()
            .map(|cell| cell.symbol().len())
            .sum::<usize>();
        if symbol_bytes <= width * MAX_SYMBOL_BYTES_PER_COLUMN {
            self.keys[screen_row] = Some((Arc::downgrade(layout), row));
            self.cells[cached].clone_from_slice(painted);
        } else if self.keys[screen_row].take().is_some() {
            self.cells[cached].fill(Cell::EMPTY);
        }
    }

    pub(super) fn truncate(&mut self, bottom: u16) {
        let rows = usize::from(bottom - self.area.y);
        self.keys.truncate(rows);
        self.cells.truncate(rows * usize::from(self.area.width));
    }
}
