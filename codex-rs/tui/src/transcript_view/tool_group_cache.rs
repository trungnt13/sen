//! Reuse visible group ranges for viewport movement, rendering, and selection.
//! Mutable groups and changed history fall back to canonical cell traversal.

use super::*;

impl CachedToolLayout {
    fn matches(&self, cells: &[Arc<dyn HistoryCell>], start: usize) -> bool {
        !self.sources.is_empty()
            && self.end <= cells.len()
            && self
                .sources
                .iter()
                .zip(&cells[start..self.end])
                .all(|(source, cell)| std::ptr::addr_eq(source.as_ptr(), Arc::as_ptr(cell)))
    }
}

impl CollapsedToolGroups {
    pub(in crate::transcript_view) fn can_scroll(&self, cells: &[Arc<dyn HistoryCell>]) -> bool {
        self.layouts
            .iter()
            .all(|(&start, entry)| entry.sources.is_empty() || entry.matches(cells, start))
    }

    pub(in crate::transcript_view) fn discard_transient_layouts(&mut self) {
        // Recompute mutable groups during wheel traversal, without repainting the entire screen.
        self.layouts.retain(|_, entry| !entry.sources.is_empty());
    }

    pub(in crate::transcript_view) fn retain_visible(&mut self, cells: &[Arc<dyn HistoryCell>]) {
        self.layouts.retain(|&start, entry| {
            // Validate only groups still on screen. Comparing every member also
            // catches in-place replacements (notably a background process exit).
            if Arc::strong_count(&entry.layout) <= 1 || !entry.matches(cells, start) {
                return false;
            }
            entry.slice = (cells.as_ptr() as usize, cells.len());
            true
        });
    }

    pub(in crate::transcript_view) fn skip_followers(
        &self,
        cells: &[Arc<dyn HistoryCell>],
        index: usize,
        direction: isize,
    ) -> usize {
        if let Some((&start, entry)) = self.layouts.range(..index).next_back()
            && index < entry.end
            && !entry.sources.is_empty()
            && entry.slice == (cells.as_ptr() as usize, cells.len())
        {
            return if direction < 0 { start } else { entry.end };
        }
        index
    }

    pub(in crate::transcript_view) fn displayed_ids(
        &self,
        cells: &[Arc<dyn HistoryCell>],
        index: usize,
    ) -> Option<Arc<[String]>> {
        let entry = self.layouts.get(&index)?;
        (entry.slice == (cells.as_ptr() as usize, cells.len())).then(|| Arc::clone(&entry.ids))
    }

    pub(in crate::transcript_view) fn pin_followers(
        &self,
        cells: &[Arc<dyn HistoryCell>],
        visible: &[VisibleRow],
        pinned: &mut HashMap<EntryKey, Arc<TextLayout>>,
    ) -> bool {
        for rows in visible.chunk_by(|a, b| a.index == b.index) {
            let row = &rows[0];
            if group_members(&row.activity_ids).is_none() {
                continue;
            }
            let Some(entry) = self.layouts.get(&row.index).filter(|entry| {
                Arc::ptr_eq(&row.layout, &entry.layout) && entry.matches(cells, row.index)
            }) else {
                // A mutable or replaced group needs the original identity-based lookup.
                return false;
            };
            let hidden = Arc::new(TextLayout::new(Vec::new(), row.layout.width));
            for cell in &cells[row.index + 1..entry.end] {
                pinned
                    .entry(EntryKey::cell(cell))
                    .or_insert_with(|| Arc::clone(&hidden));
            }
        }
        true
    }
}
