//! A conversation viewport over the app's retained cells and its current live tail.
//!
//! The app owns history and pagination. This view owns only reading/selection state and bounded
//! layout caches. Anchors address content inside an entry, so prepending history never renumbers
//! them and rewrapping does not turn a reading position into an unrelated screen row.
//! Recap tail spacing is reserved by layout and never enters selectable cell content.

mod activity;
mod bookmark;
mod composer_gap;
mod copy_mode;
mod disclosure;
mod document;
pub(crate) use document::DocumentPosition;
pub(crate) use document::DocumentTarget;
pub(crate) use document::SourceTarget;
mod follow_control;
mod footer;
mod history_scroll;
mod image_requests;
mod input;
mod layout;
mod mutations;
mod painted_rows;
mod prompt_header;
mod search;
mod select_mode;
mod selection;
mod snapshot;
mod text;
mod tool_groups;
mod turn_details;
mod turn_groups;
mod turn_tip;

use crate::terminal_hyperlinks::bidi;
use std::sync::Arc;

use crate::chatwidget::ActiveCellTranscriptKey;
use crate::history_cell::HistoryCell;
use crate::history_cell::HistoryRenderMode;
use crate::pager_overlay::TranscriptHistoryState;
use crate::terminal_hyperlinks::HyperlinkLine;
use crate::terminal_hyperlinks::TerminalHyperlink;
use crate::tui::SelectionCopy;
use ratatui::buffer::Buffer;
use ratatui::layout::Position as ScreenPosition;
use ratatui::layout::Rect;
use ratatui::style::Modifier;
use ratatui::style::Stylize;
use ratatui::text::Line;
use ratatui::widgets::Clear;
use ratatui::widgets::Widget;

use history_scroll::HistoryScroll;
use layout::LayoutCache;
use painted_rows::PaintedRows;
use search::Search;
use select_mode::SelectMode;
use selection::Selection;
use snapshot::ViewSnapshot;
pub(crate) use text::TextLayout;
use text::images;

pub(crate) use bookmark::TranscriptBookmark;
pub(crate) use input::JumpTarget;
pub(crate) use input::ViewAction;
pub(crate) use layout::ActivityTranscriptLines;
pub(crate) use tool_groups::summary_lines as tool_group_summary_lines;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum EntryKey {
    Cell(usize),
    Live,
}

impl EntryKey {
    fn cell(cell: &Arc<dyn HistoryCell>) -> Self {
        Self::Cell(Arc::as_ptr(cell).cast::<()>() as usize)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Anchor {
    key: EntryKey,
    index: usize,
    offset: usize,
    // Synthetic rows share source offsets: positive biases precede source (separators),
    // while negative biases follow it (disclosure controls).
    row_bias: isize,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum Position {
    #[default]
    Latest,
    Reading(Anchor),
}

struct VisibleRow {
    index: usize,
    row: usize,
    layout: Arc<TextLayout>,
    key: EntryKey,
    activity_ids: Arc<[String]>,
}

enum RenderContent {
    Conversation(u16), // Spare rows reserved above the passive composer.
    Transcript,
    ParkedTranscript(u16),
    Document,
}

/// Shared scrolling and interaction state for compact and detailed transcript presentations.
pub(crate) struct TranscriptView {
    pub(crate) image_protocol: Option<crate::terminal_capabilities::images::ImageProtocol>,
    pub(crate) cell_size: Option<(u32, u32)>,
    pub(crate) bidi_layout: bool,
    pub(crate) agent_links: Option<crate::backend_id::BackendId>,
    pub(crate) document_links: bool,
    pub(crate) mouse_scroll_speed: f64,
    pending_mouse_scroll: f64,
    pub(crate) copy_on_select: bool,
    pub(crate) copy_on_select_clear_selection: bool,
    pub(crate) primary_selection: bool,
    pub(crate) click_to_quote: bool,
    pub(crate) pending_quote: Option<crate::bottom_pane::PendingQuote>,
    position: Position,
    history_scroll: HistoryScroll,
    loading_area: Rect,
    follow_control: follow_control::FollowControl,
    pub(crate) show_follow_control: bool,
    copy_feedback: Option<composer_gap::CopyFeedback>,
    composer_tip: Option<(Rect, HyperlinkLine)>,
    turn_tip_key: Option<EntryKey>,
    cache: LayoutCache,
    painted_rows: Option<PaintedRows>,
    live: Option<Arc<TextLayout>>,
    live_separated: Option<Arc<TextLayout>>,
    live_key: Option<(u16, ActiveCellTranscriptKey)>,
    live_continuation: bool,
    area: Rect,
    /// Partial conversations grow upward from the composer. Scrolling still uses the full area.
    rows_area: Rect,
    aligned_cells: Option<Arc<[Arc<dyn HistoryCell>]>>, // Keep the sources the reader saw until redraw.
    clamp_after_layout: bool, // A prepend or collapse can move the scroll limit.
    content: RenderContent,
    last_rendered_width: u16,
    prompt_header_target: Option<(Rect, EntryKey)>,
    suppressed_prompt_header: Option<prompt_header::SuppressedHeader>,
    visible: Vec<VisibleRow>,
    parked_indices: Box<[usize]>,
    selection: Option<Selection>,
    select_mode: Option<SelectMode>,
    select_reveal_pending: bool,
    pending_document_jump: Option<document::DocumentJump>,
    markdown_highlight: Option<document::MarkdownHighlight>,
    copy_mode: Option<copy_mode::CopyMode>,
    held_reading: Option<ViewSnapshot>,
    search: Search,
    detailed: bool,
    mode: HistoryRenderMode,
    pub(crate) history: TranscriptHistoryState,
    highlight: Option<usize>,
    saved_position: Option<Position>,
    unseen_activity: bool,
    tail_visible: bool,
    last_tail: Option<EntryKey>,
    last_click: Option<(std::time::Instant, u16, u16, u8)>,
    disclosure: disclosure::Disclosure,
    collapsed_tools: tool_groups::CollapsedToolGroups,
    turn_groups: std::cell::RefCell<turn_groups::TurnGroups>,
    turn_details: Option<turn_details::TurnDetails>,
}

impl Default for TranscriptView {
    fn default() -> Self {
        Self {
            image_protocol: None,
            cell_size: None,
            bidi_layout: false,
            agent_links: None,
            document_links: false,
            mouse_scroll_speed: 1.0,
            pending_mouse_scroll: 0.0,
            copy_on_select: false,
            copy_on_select_clear_selection: false,
            primary_selection: false,
            click_to_quote: false,
            pending_quote: None,
            position: Position::Latest,
            history_scroll: HistoryScroll::Idle,
            loading_area: Rect::default(),
            follow_control: follow_control::FollowControl::default(),
            show_follow_control: true,
            copy_feedback: None,
            composer_tip: None,
            turn_tip_key: None,
            cache: LayoutCache::default(),
            painted_rows: None,
            live: None,
            live_separated: None,
            live_key: None,
            live_continuation: false,
            area: Rect::default(),
            rows_area: Rect::default(),
            aligned_cells: None,
            clamp_after_layout: false,
            content: RenderContent::Transcript,
            last_rendered_width: 0,
            prompt_header_target: None,
            suppressed_prompt_header: None,
            visible: Vec::new(),
            parked_indices: Box::default(),
            selection: None,
            select_mode: None,
            select_reveal_pending: false,
            pending_document_jump: None,
            markdown_highlight: None,
            copy_mode: None,
            held_reading: None,
            search: Search::default(),
            detailed: false,
            mode: HistoryRenderMode::Rich,
            history: TranscriptHistoryState::Idle,
            highlight: None,
            saved_position: None,
            unseen_activity: false,
            tail_visible: true,
            last_tail: None,
            last_click: None,
            disclosure: disclosure::Disclosure::default(),
            collapsed_tools: tool_groups::CollapsedToolGroups::default(),
            turn_groups: std::cell::RefCell::default(),
            turn_details: None,
        }
    }
}

impl TranscriptView {
    pub(crate) fn can_scroll_without_refresh(
        &self,
        cells: &[Arc<dyn HistoryCell>],
        live_key: Option<ActiveCellTranscriptKey>,
    ) -> bool {
        !self.area.is_empty()
            && self.parked_indices.is_empty()
            && (self.aligned_cells.is_none() || self.snapshot().is_some())
            && !self.cache.has_mutable_source()
            && self.collapsed_tools.can_scroll(cells)
            && self.last_tail == cells.last().map(EntryKey::cell)
            && self.live_key.map(|(_, key)| key) == live_key
    }

    /// Downward scrolling uses the body height to decide when to resume following.
    pub(crate) fn prompt_header_height_changed(&self, cells: &[Arc<dyn HistoryCell>]) -> bool {
        let Position::Reading(anchor) = self.position else {
            return false;
        };
        if self.suppressed_prompt_header.is_some() {
            return true;
        }
        if self
            .visible
            .first()
            .is_some_and(|row| row.key == anchor.key)
        {
            return false;
        }
        let pinned = self.prompt_header_target.is_some();
        let height = self.area.height + u16::from(pinned);
        let snapshot = self.snapshot_cells();
        let cells = snapshot.as_deref().unwrap_or(cells);
        height >= 4
            && pinned
                != self
                    .prompt_header_line(cells, anchor.index, self.area.width)
                    .is_some()
    }

    /// Rows left after the last render, including all startup notices and live entries.
    /// Callers can paint temporary UI here without changing selection or saved history.
    pub(crate) fn remaining_area(&self) -> Rect {
        let used = self.rows_area.bottom() - self.area.top();
        Rect {
            y: self.area.y + used,
            height: self.area.height - used,
            ..self.area
        }
    }

    pub(crate) fn render(&mut self, area: Rect, buf: &mut Buffer, cells: &[Arc<dyn HistoryCell>]) {
        self.paint_rows(area, buf, cells, RenderContent::Transcript);
        self.finish_collapse_layout(cells);
    }

    fn begin_frame(&mut self, area: Rect, cells: &[Arc<dyn HistoryCell>]) -> u16 {
        let previous_viewport_height = self.area.height
            + u16::from(self.prompt_header_target.is_some())
            + self.loading_area.height;
        self.composer_tip = None;
        self.prompt_header_target = None;
        if self.cache.begin_frame(area.height, self.cell_size) {
            self.painted_rows = None;
            self.collapsed_tools.invalidate_layouts();
        }
        self.sync_history_tail(cells);
        self.cell_size = self.cache.cell_size();
        previous_viewport_height
    }

    fn paint_rows(
        &mut self,
        area: Rect,
        buf: &mut Buffer,
        current_cells: &[Arc<dyn HistoryCell>],
        content: RenderContent,
    ) {
        let previous_viewport_height = self.begin_frame(area, current_cells);
        // Keep text under the pointer through a drag or multi-click, even if the page arrives.
        let keep_inset = !std::mem::take(&mut self.loading_area).is_empty()
            // A short conversation already has space above it. Let the new page fill that space.
            && (self.aligned_cells.is_none() || self.is_loading_history())
            && self.position != Position::Latest
            && !(self.search.is_active() || self.is_select_mode())
            && (self.last_click.is_some()
                || self.selection.as_ref().is_some_and(|s| s.dragging)
                || self.reveal_pending());
        let snapshot = self.snapshot_cells();
        let cells = snapshot.as_deref().unwrap_or(current_cells);
        let suppressed_prompt_header = self.suppressed_prompt_header.take();
        let previous_height = self.area.height;
        let resized = self.last_rendered_width != area.width || self.area.bottom() != area.bottom();
        self.last_rendered_width = area.width;
        let mut drag_top = None;
        if matches!(
            content,
            RenderContent::Conversation(_) | RenderContent::ParkedTranscript(_)
        ) && (self.history.has_unloaded_history() || self.aligned_cells.is_some())
            && let Some(selection) = self.selection.as_mut().filter(|s| s.dragging)
        {
            let clipped = self.aligned_cells.is_some() && self.rows_area.bottom() > area.bottom();
            if area.is_empty() || self.rows_area.x != area.x || self.rows_area.width != area.width {
                (selection.pointer, selection.snapshot.aligned_y) = (None, None);
            } else if selection.moved && clipped {
                selection.pointer = selection.pointer.filter(|p| p.y <= self.area.top());
            }
            drag_top = (!self.rows_area.is_empty()).then_some(self.rows_area.y);
        }
        let select_width_changed = self
            .visible
            .first()
            .is_some_and(|row| row.layout.width != area.width);
        self.prepare_width(area.width);
        self.area = area;
        self.content = content;
        self.normalize_selection(cells);
        if resized {
            self.reveal_copy_context(cells);
            self.clamp_after_layout |= self.history.has_unloaded_history()
                && !self.has_active_interaction()
                && self.snapshot().is_some_and(|s| s.aligned_y.is_some());
        }
        self.visible.clear();
        self.parked_indices = Box::default();
        let previous = snapshot.clone().or(self.aligned_cells.take());
        if area.is_empty() {
            self.painted_rows = None;
            self.rows_area = Rect { height: 0, ..area };
            self.tail_visible = false;
            return;
        }
        if self.pending_document_jump.is_some() {
            self.apply_document_jump(cells);
        }
        let select_reveal_pending = std::mem::take(&mut self.select_reveal_pending);
        if (resized
            || select_width_changed
            || previous_viewport_height != area.height
            || select_reveal_pending)
            && self.is_select_mode()
        {
            self.reveal_select_cursor(cells);
        }
        if let Some((key, control_offset)) = self.disclosure.anchor_control.take()
            && let Position::Reading(mut anchor) = self.position
            && anchor.key == key
            && let Some(layout) = self.layout(cells, anchor.index)
            && let Some(row) = layout.disclosure_row()
        {
            let row = row + control_offset;
            anchor.offset = layout.position_at(row, /*column*/ 0);
            anchor.row_bias = layout.row_for_offset(anchor.offset) as isize - row as isize;
            self.position = Position::Reading(anchor);
        }
        // Closing a disclosure can leave its reading anchor below the new scroll limit.
        let clamp_start = self.clamp_after_layout
            && self.selection.as_ref().is_none_or(|s| !s.dragging)
            && matches!(self.position, Position::Reading(_));
        let render_start = |view: &mut Self| {
            let start = view.start(cells);
            if clamp_start {
                start.min(view.bottom_start(cells))
            } else {
                start
            }
        };
        let initial_start = render_start(self);
        let initial_position = self.position;
        let mut start = initial_start;
        let mut body = area;
        let header_position = prompt_header::SuppressedHeader {
            viewport: area,
            key: self.entry_key(cells, start.0),
            row: start.1,
        };
        let waiting =
            self.waiting_for_older_page() && self.history == TranscriptHistoryState::LoadingOlder;
        if area.height > 1 && (waiting || keep_inset) {
            let labels = [history_scroll::LOADING_MESSAGE, "Loading…", "…"];
            let message =
                crate::footer_hint::first_fitting_line(labels.map(Line::from), area.width);
            // Keep at least half of a short viewport available for messages.
            let slot = Rect {
                height: (area.height / 2).min(3),
                ..area
            };
            let (region, label) = Self::loading_label(slot, message);
            if self.is_loading_history() {
                label.render(region, buf);
            }
            body.y += region.height;
            body.height -= region.height;
            self.area = body;
            start = render_start(self);
            self.loading_area = Rect {
                height: region.height,
                ..area
            };
        } else if matches!(self.position, Position::Reading(_))
            && suppressed_prompt_header.as_ref() == Some(&header_position)
        {
            // Freezing follow must preserve a header that yielded to the next visible prompt.
            self.suppressed_prompt_header = Some(header_position);
        } else if area.height >= 4
            && self
                .prompt_header_line(cells, start.0, area.width)
                .is_some()
        {
            body = Rect::new(area.x, area.y + 1, area.width, area.height - 1);
            let resized = resized || previous_height != body.height;
            self.area = body;
            // Copy targets must also leave context after the prompt reserves its row.
            if resized {
                self.reveal_copy_context(cells);
            }
            // The bottom limit changes after reserving the header row.
            start = render_start(self);
            if let Some((header, key)) = self.prompt_header_line(cells, start.0, area.width) {
                let header_area = Rect::new(area.x, area.y, area.width, /*height*/ 1);
                Clear.render(header_area, buf);
                header.render(header_area, buf);
                self.prompt_header_target = Some((header_area, key));
            } else {
                body = area;
                self.area = area;
                start = initial_start;
                if resized && self.copy_mode.is_some() {
                    self.position = initial_position;
                }
                self.suppressed_prompt_header = Some(header_position);
            }
        }
        let area = body;
        let (mut index, mut row) = start;
        while self.visible.len() < usize::from(area.height) {
            let Some(layout) = self.layout(cells, index) else {
                break;
            };
            let remaining = usize::from(area.height) - self.visible.len();
            let end = layout.row_count().min(row + remaining);
            if row < end {
                let key = self.entry_key(cells, index);
                let activity_ids = self.displayed_activity_ids(cells, index);
                self.visible.extend((row..end).map(|row| VisibleRow {
                    index,
                    row,
                    layout: Arc::clone(&layout),
                    key,
                    activity_ids: Arc::clone(&activity_ids),
                }));
            }
            if self.visible.len() < usize::from(area.height) {
                index = self.skip_hidden_activity(cells, index + 1, /*direction*/ 1);
                row = 0;
            }
        }
        let height = self.visible.len() as u16;
        self.rows_area = Rect { height, ..area };
        if let RenderContent::Conversation(inset) | RenderContent::ParkedTranscript(inset) = self.content
            // Find and Copy can leave a short slice of a much longer conversation on screen.
            && (drag_top.is_some() || self.history.has_unloaded_history()
                && height < area.height
                && (self.is_following() || start <= self.bottom_start(cells)))
            && let Some(last) = self.visible.last()
        {
            let spare = (area.height - height).saturating_sub(inset);
            let gap = u16::from(cells.get(last.index).is_some_and(|cell| {
                cell.as_any()
                    .is::<crate::history_cell::ThreadRecapHistoryCell>()
            }));
            let top = area.y + spare.saturating_sub(gap);
            self.rows_area.y = drag_top.unwrap_or(top).clamp(area.y, top);
            if self.rows_area.y > area.y {
                let key = EntryKey::cell;
                let same = |old: &Arc<[_]>| old.iter().map(key).eq(cells.iter().map(key));
                self.aligned_cells = Some(previous.filter(same).unwrap_or_else(|| cells.into()));
            }
        }
        if matches!(
            self.content,
            RenderContent::Conversation(_) | RenderContent::Transcript
        ) && area.intersection(buf.area) == area
        {
            if self
                .painted_rows
                .as_ref()
                .is_none_or(|paint| paint.area != area)
            {
                self.painted_rows = Some(PaintedRows::new(area));
            }
            Clear.render(
                Rect {
                    height: self.rows_area.y - area.y,
                    ..area
                },
                buf,
            );
            let bottom = self.rows_area.bottom();
            Clear.render(
                Rect {
                    y: bottom,
                    height: area.bottom() - bottom,
                    ..area
                },
                buf,
            );
            if let Some(paint) = &mut self.painted_rows {
                paint.truncate(bottom);
            }
        } else {
            self.painted_rows = None;
            Clear.render(area, buf);
        }
        for (row_area, visible) in self.rows_area.rows().zip(&self.visible) {
            let (index, row, layout) = (visible.index, visible.row, &visible.layout);
            if let Some(paint) = &mut self.painted_rows {
                paint.paint(row_area, buf, layout, row);
            } else {
                layout.render(row_area, buf, row);
            }
            if self.agent_links.is_some() {
                layout.underline_agent_links(row_area, buf, row);
            }
            self.render_disclosure(&visible.activity_ids, layout, row, row_area, buf);
            if self.highlight == Some(index) && self.selection.is_none() && !self.search.is_active()
            {
                layout.highlight(0..layout.text().len(), row_area, buf, row);
            }
        }
        if let Some(pointer) = self
            .selection
            .as_ref()
            .filter(|selection| selection.dragging && selection.moved)
            .and_then(|selection| selection.pointer)
        {
            self.extend_selection(pointer.x, pointer.y);
        }
        self.tail_visible = match self.content {
            // Documents have immutable chunks and no hidden reasoning or live tail.
            RenderContent::Document => !self.document_has_rows_below(cells),
            _ => self.current_tail_is_visible(current_cells),
        };
        if self.tail_visible {
            self.unseen_activity = false;
        }
        self.render_selection(buf);
        if self.history == TranscriptHistoryState::LoadingBeginning && self.is_following() {
            self.scroll(current_cells, /*rows*/ 0);
        }
        self.render_search(buf);
        self.render_select_cursor(buf);
    }

    pub(crate) fn trim_parked_cache(&mut self) {
        self.cache.retain_shared_layouts();
        self.painted_rows = None;
    }

    fn visible_row(&self, y: u16) -> Option<&VisibleRow> {
        self.visible.get(y.checked_sub(self.rows_area.y)? as usize)
    }

    fn raw_link_at(&self, pointer: ScreenPosition) -> Option<&TerminalHyperlink> {
        if !self.area.contains(pointer) {
            return None;
        }
        let row = self.visible_row(pointer.y)?;
        row.layout.raw_link_at(row.row, pointer.x - self.area.x)
    }

    fn link_regions(
        &self,
        include: impl Fn(&TerminalHyperlink) -> bool + Copy,
    ) -> impl Iterator<Item = (&TerminalHyperlink, Rect)> {
        let area = self.rows_area;
        (area.top()..area.bottom())
            .zip(&self.visible)
            .flat_map(move |(y, row)| {
                let (inset, links) = row.layout.row_links(row.row).unwrap_or((0, &[]));
                links
                    .iter()
                    .filter(move |link| include(link))
                    .filter_map(move |link| {
                        let columns = (inset + link.columns.start)
                            ..(inset + link.columns.end).min(usize::from(area.width));
                        (!columns.is_empty()).then(|| {
                            (
                                link,
                                Rect::new(
                                    area.x + columns.start as u16,
                                    y,
                                    columns.len() as u16,
                                    1,
                                ),
                            )
                        })
                    })
            })
    }

    /// Collect only the visible fragments of this occurrence, even when a URL is repeated.
    pub(crate) fn link_areas_at(&self, pointer: ScreenPosition) -> Vec<Rect> {
        let Some(hit_link) = self.raw_link_at(pointer) else {
            return Vec::new();
        };
        self.link_regions(|link| link.same_occurrence(hit_link))
            .map(|(_, area)| area)
            .collect()
    }

    pub(crate) fn paint_link_hover(buf: &mut Buffer, areas: &[Rect]) {
        for point in areas.iter().copied().flat_map(Rect::positions) {
            let cell = &mut buf[point];
            // Find uses reverse video without an underline to distinguish matches from code.
            if !cell.modifier.contains(Modifier::REVERSED) {
                cell.modifier.remove(Modifier::UNDERLINED);
            }
        }
    }

    pub(crate) fn highlight_link(buf: &mut Buffer, areas: &[Rect]) {
        for point in areas.iter().copied().flat_map(Rect::positions) {
            let cell = &mut buf[point];
            // A Find hit already uses reverse video. Keep the match visible within the link.
            if cell.modifier.contains(Modifier::REVERSED) {
                cell.modifier.toggle(Modifier::BOLD);
                cell.modifier.remove(Modifier::UNDERLINED);
            }
            cell.modifier.insert(Modifier::REVERSED);
        }
    }

    /// Persist the clamped reading position after the last paint at the final viewport height.
    pub(crate) fn finish_collapse_layout(&mut self, cells: &[Arc<dyn HistoryCell>]) {
        if self.area.is_empty()
            || self.selection.as_ref().is_some_and(|s| s.dragging)
            || !std::mem::take(&mut self.clamp_after_layout)
            || !matches!(self.position, Position::Reading(_))
        {
            return;
        }
        let snapshot = self.snapshot_cells();
        let cells = snapshot.as_deref().unwrap_or(cells);
        let start = self.start(cells);
        if let Some(first) = self.visible.first()
            && (first.index, first.row) < start
        {
            let (index, row, layout) = (first.index, first.row, Arc::clone(&first.layout));
            self.read_from_row(cells, index, row, &layout);
        }
    }

    pub(crate) fn request_visible_images(
        &mut self,
        frames: &crate::tui::FrameRequester,
        local_workspace: impl Future<Output = bool> + Send + 'static,
        streaming: Option<&Arc<dyn HistoryCell>>,
    ) {
        if self.image_protocol.is_none() || self.mode != HistoryRenderMode::Rich {
            return;
        }
        let streaming = streaming.map(EntryKey::cell);
        let visible = self
            .visible
            .chunk_by(|a, b| a.index == b.index)
            .filter(|rows| Some(rows[0].key) != streaming)
            .flat_map(|rows| {
                let first = &rows[0];
                images::visible_requests(&first.layout, first.row..first.row + rows.len())
            });
        self.cache.images.request(visible, frames, local_workspace);
    }

    pub(crate) fn image_placements(&self) -> Vec<crate::transcript_image::ImagePlacement> {
        let mut placements = Vec::new();
        let mut y = self.rows_area.y;
        for rows in self.visible.chunk_by(|a, b| a.index == b.index) {
            let entry_y = y;
            y += rows.len() as u16;
            let visible = &rows[0];
            for (start, indent, image) in images::regions(&visible.layout) {
                let top = start.max(visible.row);
                let bottom = (start + usize::from(image.rows)).min(visible.row + rows.len());
                if top >= bottom
                    || !image.fits(self.area.width.saturating_sub(indent), self.cell_size)
                {
                    continue;
                }
                placements.push(crate::transcript_image::ImagePlacement {
                    image: Arc::clone(image),
                    area: Rect::new(
                        self.area.x + indent,
                        entry_y + (top - visible.row) as u16,
                        image.columns,
                        (bottom - top) as u16,
                    ),
                    first_row: top - start,
                    file: None,
                    terminal_id: None,
                });
            }
        }
        placements
    }

    /// Update the visible tool summary or individual activity and its auxiliary output.
    pub(crate) fn sync_tool_tail(
        &mut self,
        width: u16,
        key: Option<ActiveCellTranscriptKey>,
        (summary, expanded): (Option<turn_details::TurnRow>, bool),
        active: Option<&dyn HistoryCell>,
        auxiliary: impl FnOnce(u16) -> Vec<HyperlinkLine>,
    ) -> bool {
        if let Some(row) = summary {
            let bidi_layout = self.bidi_layout;
            self.sync_live_layout(width, key, |width| {
                let lines = bidi::session_lines(auxiliary(width), bidi_layout);
                Some(row.layout(
                    width,
                    expanded,
                    active,
                    lines,
                    bidi_layout,
                    /*first_open*/ false,
                ))
            })
        } else {
            let mode = self.mode;
            self.sync_live_activity_tail(width, key, expanded, |width| {
                ActivityTranscriptLines::from_cell(active, mode, width, expanded, auxiliary(width))
            })
        }
    }

    /// Reflow the captured live owner without treating a passive paint as reading new output.
    pub(crate) fn render_parked(
        &mut self,
        area: Rect,
        buffer: &mut Buffer,
        cells: &[Arc<dyn HistoryCell>],
        active: Option<&dyn HistoryCell>,
        auxiliary: &[HyperlinkLine],
        collapse_turn_details: bool,
        inset: u16,
    ) {
        let width = area.width;
        // A retained chat paints no composer gap. Its old button may now overlap a link.
        self.render_follow_control(/*area*/ None, buffer);
        self.sync_history_tail(cells);
        let unseen_activity = self.unseen_activity;
        let (summary, expanded) = self.sync_live_tool_summary(cells, collapse_turn_details, active);
        let lines = |width| {
            let mut lines = active.map_or_else(Vec::new, |c| c.transcript_hyperlink_lines(width));
            if !lines.is_empty() && !auxiliary.is_empty() {
                lines.push("".into());
            }
            lines.extend_from_slice(auxiliary);
            (!lines.is_empty()).then_some(lines)
        };
        self.sync_search_live_tail(width, /*key*/ None, lines);
        if self.detailed {
            self.sync_live_tail(width, /*key*/ None, lines);
        } else {
            self.sync_tool_tail(width, /*key*/ None, (summary, expanded), active, |_| {
                auxiliary.to_vec()
            });
        }
        let position = self.position;
        self.turn_tip_key = None;
        self.paint_rows(area, buffer, cells, RenderContent::ParkedTranscript(inset));
        if self.is_select_mode() && self.position != position {
            self.position = position;
            // Reveal again if this pane becomes active without another resize.
            self.select_reveal_pending = true;
        }
        self.finish_collapse_layout(cells);
        self.unseen_activity = unseen_activity;
    }

    pub(crate) fn sync_live_tail(
        &mut self,
        width: u16,
        key: Option<ActiveCellTranscriptKey>,
        lines: impl FnOnce(u16) -> Option<Vec<HyperlinkLine>>,
    ) -> bool {
        let bidi_layout = self.bidi_layout;
        self.sync_live_layout(width, key, |width| {
            lines(width)
                .map(|lines| TextLayout::new(bidi::session_lines(lines, bidi_layout), width))
        })
    }

    pub(crate) fn sync_live_activity_tail(
        &mut self,
        width: u16,
        key: Option<ActiveCellTranscriptKey>,
        expanded: bool,
        lines: impl FnOnce(u16) -> Option<ActivityTranscriptLines>,
    ) -> bool {
        let shortcut = self
            .disclosure
            .keymap
            .primary_hint(crate::keymap::KeymapContext::Global, "open_transcript");
        let bidi_layout = self.bidi_layout;
        self.sync_live_layout(width, key, |width| {
            lines(width)
                .map(|lines| layout::activity_layout(lines, width, expanded, bidi_layout, shortcut))
        })
    }

    pub(crate) fn sync_live_layout(
        &mut self,
        width: u16,
        key: Option<ActiveCellTranscriptKey>,
        layout: impl FnOnce(u16) -> Option<TextLayout>,
    ) -> bool {
        let next = key.map(|key| (width, key));
        if key.is_some_and(|key| key.cacheable) && self.live_key == next {
            return false;
        }
        let revision_changed = self.live_key.is_none()
            || self.live_key.map(|(_, key)| key.revision) != next.map(|(_, key)| key.revision);
        self.live_key = next;
        self.live_separated = None;
        self.live_continuation = key.is_some_and(|key| key.is_stream_continuation);
        let live = layout(width).map(Arc::new);
        if self.live.as_ref().map(|layout| layout.activity_content())
            != live.as_ref().map(|layout| layout.activity_content())
        {
            if !self.is_following() && revision_changed && live.is_some() {
                self.unseen_activity = true;
            }
            self.invalidate_live_search();
        }
        let changed = self.live.is_some() || live.is_some();
        self.live = live;
        changed
    }

    /// Drop pinned cells and layouts without moving the reading position.
    fn discard_retained_selection(&mut self) {
        self.selection = None;
        self.select_mode = None;
        self.pending_quote = None;
        self.copy_mode = None;
        self.release_live_reading();
    }

    pub(crate) fn set_presentation(&mut self, detailed: bool, mode: HistoryRenderMode) {
        if self.detailed == detailed && self.mode == mode {
            return;
        }
        self.discard_retained_selection();
        self.history_scroll = HistoryScroll::Idle;
        self.cache.clear();
        self.collapsed_tools.invalidate_layouts();
        self.suppressed_prompt_header = None;
        self.live_key = None;
        // Keep search's origin independent of either presentation's saved position.
        if self.detailed != detailed && !self.search.is_active() {
            let previous = self.position;
            self.position = self.saved_position.take().unwrap_or(previous);
            self.saved_position = Some(previous);
        }
        self.restart_search();
        self.detailed = detailed;
        self.mode = mode;
    }

    pub(crate) fn has_active_interaction(&self) -> bool {
        self.is_select_mode()
            || self.selection.is_some()
            || self.search.is_active()
            || self.is_activity_focused()
    }

    pub(crate) fn is_detailed(&self) -> bool {
        self.detailed
    }

    pub(crate) fn is_following(&self) -> bool {
        self.select_mode.is_none() && self.selection.is_none() && self.position == Position::Latest
    }

    /// Hold the current reading position until every older page has arrived.
    pub(crate) fn jump_to_beginning(&mut self, cells: &[Arc<dyn HistoryCell>]) {
        self.pending_quote = None;
        self.history_scroll = HistoryScroll::Idle;
        if !self.detailed
            && !self.is_select_mode()
            && let Some(index) = cells
                .iter()
                .rposition(|cell| cell.as_any().is::<crate::history_cell::ClearScreenHeader>())
        {
            self.jump_to_entry(cells, index);
            return;
        }
        if self.history == TranscriptHistoryState::LoadingBeginning {
            return;
        }
        if self.history.has_unloaded_history() {
            self.scroll(cells, /*rows*/ 0);
            self.history = TranscriptHistoryState::LoadingBeginning;
        } else {
            self.jump_to_entry(cells, /*index*/ 0);
        }
    }

    pub(crate) fn jump_to_offset(&mut self, cells: &[Arc<dyn HistoryCell>], offset: usize) {
        self.position = Position::Reading(Anchor {
            key: self.entry_key(cells, /*index*/ 0),
            index: 0,
            offset,
            row_bias: 0,
        });
    }

    pub(crate) fn jump_to_latest(&mut self) {
        self.pending_quote = None;
        self.disclosure.resume_after_approval = None;
        self.cancel_search();
        self.cancel_beginning();
        self.position = Position::Latest;
        self.selection = None;
        self.select_mode = None;
        self.copy_mode = None;
        self.release_live_reading();
        self.unseen_activity = false;
        self.disclosure.focused = None;
    }

    pub(crate) fn scroll(&mut self, cells: &[Arc<dyn HistoryCell>], rows: isize) {
        // A relative scroll starts at the requested line, even before repaint.
        // Keep the jump pending if the viewport or document isn't ready.
        if rows != 0 && self.pending_document_jump.is_some() {
            self.apply_document_jump(cells);
            if self.pending_document_jump.is_some() {
                return;
            }
        }
        // The last wheel tick can arrive after the reply but before its first frame.
        if rows < 0 && self.reveal_pending() {
            return;
        }
        self.pending_quote = None;
        if rows != 0 {
            self.collapsed_tools.discard_transient_layouts();
            self.disclosure.resume_after_approval = None;
            self.last_click = None;
            self.cancel_beginning();
        }
        self.scroll_rows(cells, rows);
    }

    fn scroll_rows(&mut self, cells: &[Arc<dyn HistoryCell>], rows: isize) {
        if self.area.is_empty() {
            return;
        }
        let current_cells = cells;
        let snapshot = self.snapshot_cells();
        let cells = snapshot.as_deref().unwrap_or(cells);
        let start = self.start(cells);
        let (index, row) = self.move_rows(cells, start.0, start.1, rows);
        if rows < 0
            && (index, row) == start
            && self.is_following()
            && !self.history.has_unloaded_history()
        {
            return;
        }
        if (index, row) != start
            && let Some(selection) = &mut self.selection
        {
            selection.resume_on_empty = false;
        }
        // Anchor visible content, not a hidden header that stays ahead of every older page.
        let index = self.next_nonempty(cells, index).unwrap_or(index);
        if rows > 0 && (index, row) >= self.bottom_start(cells) {
            if self.selection.is_none() && !self.search.is_active() {
                self.jump_to_latest();
            } else {
                self.release_live_reading();
                self.position = Position::Latest;
            }
            return;
        }
        if let Some(layout) = self.layout(cells, index) {
            let first_row = usize::from(layout.separated);
            let row = if rows < 0
                && self.history.has_unloaded_history()
                && row <= first_row
                && !self.has_active_interaction()
                && self.highlight.is_none()
                && self.next_nonempty(cells, /*index*/ 0) == Some(index)
            {
                // A hidden session header leaves a separator before the first message.
                // Further wheel ticks must not bounce between it and the message.
                if self.history_scroll == HistoryScroll::Idle {
                    self.history_scroll = HistoryScroll::Waiting;
                }
                first_row
            } else {
                row
            };
            self.read_from_row(cells, index, row, &layout);
            self.hold_live_reading(current_cells, layout);
        }
    }

    fn read_from_row(
        &mut self,
        cells: &[Arc<dyn HistoryCell>],
        index: usize,
        row: usize,
        layout: &Arc<TextLayout>,
    ) {
        let offset = layout.position_at(row, /*column*/ 0);
        self.position = Position::Reading(Anchor {
            key: self.entry_key(cells, index),
            index,
            offset,
            row_bias: layout.row_for_offset(offset) as isize - row as isize,
        });
    }

    pub(crate) fn jump_to_entry(&mut self, cells: &[Arc<dyn HistoryCell>], index: usize) {
        self.pending_quote = None;
        self.last_click = None;
        self.cancel_beginning();
        self.release_live_reading();
        let snapshot = self.snapshot_cells();
        let cells = snapshot.as_deref().unwrap_or(cells);
        let row_bias = self
            .layout(cells, index)
            .map_or(/*default*/ 0, |layout| layout.header_row_bias());
        self.position = Position::Reading(Anchor {
            key: self.entry_key(cells, index),
            index,
            offset: 0,
            row_bias,
        });
    }

    pub(crate) fn cancel_beginning(&mut self) {
        // Later navigation supersedes a document jump even before its first paint.
        self.pending_document_jump = None;
        self.history_scroll = HistoryScroll::Idle;
        if self.history == TranscriptHistoryState::LoadingBeginning {
            // Keep the in-flight page, but let the user's new navigation supersede the jump.
            self.history = TranscriptHistoryState::LoadingOlder;
        }
        if let Some(mode) = &mut self.select_mode
            && mode.yank == Some(select_mode::PendingYank::Beginning)
        {
            mode.yank = None;
        }
    }

    pub(crate) fn ensure_entry_visible(&mut self, cells: &[Arc<dyn HistoryCell>], index: usize) {
        let snapshot = self.snapshot_cells();
        let cells = snapshot.as_deref().unwrap_or(cells);
        if !self.visible.iter().any(|row| {
            let start = row.layout.position_at(row.row, /*column*/ 0);
            let end = row.layout.position_at(row.row, self.area.width);
            row.index == index && !row.layout.text()[start..end].trim().is_empty()
        }) {
            // Restoring a highlight after pagination must not cancel an explicit Home jump.
            let history = self.history;
            self.jump_to_entry(cells, index);
            self.history = history;
        }
    }

    pub(crate) fn set_highlight(&mut self, index: Option<usize>) {
        if index.is_some() {
            self.history_scroll = HistoryScroll::Idle;
        }
        self.highlight = index;
    }

    pub(crate) fn needs_history(&mut self, cells: &[Arc<dyn HistoryCell>]) -> bool {
        self.copy_mode
            .as_ref()
            .is_some_and(|mode| mode.awaiting_page.is_some())
            || self.search.needs_history(self.history)
            || (self.search.allows_viewport_paging()
                && !matches!(self.history_scroll, HistoryScroll::Revealing { .. })
                && self.near_start(cells))
    }

    pub(crate) fn near_start(&mut self, cells: &[Arc<dyn HistoryCell>]) -> bool {
        if self.area.is_empty() && self.is_following() {
            return false;
        }
        let (index, row) = self.start(cells);
        let threshold = usize::from(self.area.height);
        let mut distance = row;
        if distance > threshold {
            return false;
        }
        let mut previous = index;
        while previous > 0 {
            previous = self.skip_hidden_activity(cells, previous - 1, /*direction*/ -1);
            distance = distance.saturating_add(
                self.layout(cells, previous)
                    .map_or(/*default*/ 0, |layout| layout.row_count()),
            );
            if distance > threshold {
                return false;
            }
        }
        true
    }

    fn start(&mut self, cells: &[Arc<dyn HistoryCell>]) -> (usize, usize) {
        match self.position {
            Position::Latest => self.bottom_start(cells),
            Position::Reading(anchor) => {
                let index = self.resolve(cells, anchor);
                let index = if self.is_search_expanded(anchor.key) {
                    index
                } else {
                    self.tool_group_start(cells, index).unwrap_or(index)
                };
                let row = self.layout(cells, index).map_or(/*default*/ 0, |layout| {
                    layout.reading_row(anchor.offset, anchor.row_bias)
                });
                self.position = Position::Reading(Anchor {
                    key: self.entry_key(cells, index),
                    index,
                    ..anchor
                });
                (index, row)
            }
        }
    }

    fn bottom_start(&mut self, cells: &[Arc<dyn HistoryCell>]) -> (usize, usize) {
        let snapshot = self.snapshot_cells();
        let cells = snapshot.as_deref().unwrap_or(cells);
        let has_live = self.snapshot().map_or(self.live.is_some(), |snapshot| {
            snapshot.pinned.contains_key(&EntryKey::Live)
        });
        let count = cells.len() + usize::from(has_live);
        let Some(last) = count.checked_sub(/*rhs*/ 1) else {
            return (0, 0);
        };
        let height = self
            .layout(cells, last)
            .map_or(/*default*/ 0, |l| l.row_count());
        let recap_gap = usize::from(
            self.area.height > 1
                && !has_live
                && cells.last().is_some_and(|cell| {
                    cell.as_any()
                        .is::<crate::history_cell::ThreadRecapHistoryCell>()
                }),
        );
        self.move_rows(
            cells,
            last,
            height + recap_gap,
            -((self.area.height + self.loading_area.height) as isize),
        )
    }

    fn move_rows(
        &mut self,
        cells: &[Arc<dyn HistoryCell>],
        mut index: usize,
        mut row: usize,
        rows: isize,
    ) -> (usize, usize) {
        if rows < 0 {
            let mut remaining = rows.unsigned_abs();
            while remaining > row && index > 0 {
                if !self.detailed
                    && cells.get(index).is_some_and(|cell| {
                        cell.as_any().is::<crate::history_cell::ClearScreenHeader>()
                    })
                {
                    return (index, 0);
                }
                remaining -= row;
                index = self.skip_hidden_activity(cells, index - 1, /*direction*/ -1);
                row = self
                    .layout(cells, index)
                    .map_or(/*default*/ 0, |l| l.row_count());
            }
            // At the beginning, hidden entries are not preceding content. Keep the first
            // visible entry at the same position whether it is live or committed.
            if index == 0
                && remaining >= row
                && let Some(first) = self.next_nonempty(cells, index)
                && let Some(layout) = self.layout(cells, first)
            {
                return (first, usize::from(layout.separated));
            }
            return (index, row.saturating_sub(remaining));
        }
        let mut remaining = row.saturating_add(rows as usize);
        loop {
            index = self.skip_hidden_activity(cells, index, /*direction*/ 1);
            let Some(layout) = self.layout(cells, index) else {
                break;
            };
            if remaining < layout.row_count() {
                break;
            }
            remaining -= layout.row_count();
            index += 1;
        }
        (index, remaining)
    }

    fn next_nonempty(&mut self, cells: &[Arc<dyn HistoryCell>], mut index: usize) -> Option<usize> {
        loop {
            index = self.skip_hidden_activity(cells, index, /*direction*/ 1);
            let Some(layout) = self.layout(cells, index) else {
                break;
            };
            if layout.row_count() > 0 {
                return Some(index);
            }
            index += 1;
        }
        None
    }

    fn resolve(&self, cells: &[Arc<dyn HistoryCell>], anchor: Anchor) -> usize {
        let snapshot = self.snapshot_cells();
        let cells = snapshot.as_deref().unwrap_or(cells);
        if anchor.key == EntryKey::Live {
            return cells.len();
        }
        if cells
            .get(anchor.index)
            .is_some_and(|cell| EntryKey::cell(cell) == anchor.key)
        {
            return anchor.index;
        }
        cells
            .iter()
            .position(|cell| EntryKey::cell(cell) == anchor.key)
            .unwrap_or_else(|| anchor.index.min(cells.len().saturating_sub(/*rhs*/ 1)))
    }

    fn entry_key(&self, cells: &[Arc<dyn HistoryCell>], index: usize) -> EntryKey {
        let snapshot = self.snapshot_cells();
        let cells = snapshot.as_deref().unwrap_or(cells);
        cells.get(index).map_or(EntryKey::Live, EntryKey::cell)
    }
}

#[cfg(test)]
#[path = "transcript_view_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "transcript_view/markdown_copy_tests.rs"]
mod markdown_copy_tests;

#[cfg(test)]
#[path = "transcript_view/copy_on_select_tests.rs"]
mod copy_on_select_tests;
