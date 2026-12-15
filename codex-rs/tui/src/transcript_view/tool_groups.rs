//! Optional presentation groups over unchanged history cells.
//! Each group opens to the original previews, not full tool output.

#[path = "tool_group_cache.rs"]
mod cache;

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::collections::HashMap;
use std::collections::HashSet;
use std::sync::Weak;

use crate::exec_cell::ExecCell;
use crate::history_cell::ToolCallSummary;
use crate::history_cell::UnifiedExecInteractionCell;
use crate::history_cell::command_names;
use crate::line_truncation::truncate_line_with_ellipsis_if_overflow;
use crate::thread_transcript::is_hidden_activity_detail;

use super::*;

#[derive(Default)]
pub(super) struct CollapsedToolGroups {
    enabled: bool,
    max_lines: usize,
    summaries: RefCell<HashMap<EntryKey, CachedToolSummary>>,
    layouts: BTreeMap<usize, CachedToolLayout>,
}

struct CachedToolLayout {
    layout: Arc<TextLayout>,
    end: usize,
    slice: (usize, usize),
    sources: Vec<Weak<dyn HistoryCell>>,
    ids: Arc<[String]>,
    totals: GroupTotals,
}

#[derive(Default)]
struct GroupTotals {
    summary: ToolCallSummary,
    counted: HashSet<String>,
    exits: Vec<String>,
}

struct CachedToolSummary {
    source: Weak<dyn HistoryCell>,
    summary: Option<GroupMember>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum GroupKind {
    Routine,
    Exited,
}

impl GroupKind {
    fn disclosure_id(self, leader: &dyn HistoryCell) -> Option<String> {
        let id = leader.activity_ids().into_iter().next()?;
        let kind = match self {
            Self::Routine => "routine",
            Self::Exited => "exited",
        };
        Some(format!("tool-group:{kind}:{id}"))
    }
}

// Keep member identities for focus, reading anchors and snapshots. Only the header
// owns the fold: inspecting a live command must not open its whole group on commit.
pub(super) fn expansion_ids(ids: &[String]) -> &[String] {
    match ids {
        [header, ..] if header.starts_with("tool-group:") => &ids[..1],
        _ => ids,
    }
}

#[derive(Clone)]
enum GroupMember {
    Routine(ToolCallSummary),
    Exited(String),
}

impl GroupMember {
    fn kind(&self) -> GroupKind {
        match self {
            Self::Routine(_) => GroupKind::Routine,
            Self::Exited(_) => GroupKind::Exited,
        }
    }
}

fn group_member(cell: &dyn HistoryCell) -> Option<GroupMember> {
    if let Some(summary) = cell.tool_call_summary() {
        return Some(GroupMember::Routine(summary));
    }
    let exec = cell.as_any().downcast_ref::<ExecCell>()?;
    let [call] = exec.group.calls.as_slice() else {
        // A combined exploration cell cannot be split without reordering its previews.
        return None;
    };
    if exec.is_active() || call.is_user_shell_command() || call.is_unified_exec_interaction() {
        return None;
    }
    let status = call.output.as_ref()?.reported_nonzero_exit()?;
    let names = command_names(&call.command);
    let name = match names.as_slice() {
        [name] => Some(name.as_str()),
        [] => None,
        [_, _, ..] => call
            .command
            .first()
            .and_then(|shell| shell.rsplit(['/', '\\']).next()),
    };
    let label = name.map_or_else(|| status.to_string(), |name| format!("{status}:{name}"));
    Some(GroupMember::Exited(label))
}

impl CollapsedToolGroups {
    pub(super) fn invalidate_layouts(&mut self) {
        self.layouts.clear();
        self.summaries
            .get_mut()
            .retain(|_, entry| entry.source.strong_count() > 0);
    }

    fn summary(&self, cell: &Arc<dyn HistoryCell>) -> Option<GroupMember> {
        if !cell.has_stable_transcript_height() {
            return group_member(cell.as_ref());
        }
        self.summaries
            .borrow_mut()
            .entry(EntryKey::cell(cell))
            .or_insert_with(|| CachedToolSummary {
                source: Arc::downgrade(cell),
                summary: group_member(cell.as_ref()),
            })
            .summary
            .clone()
    }
}

impl TranscriptView {
    pub(crate) fn set_collapse_tool_calls(&mut self, enabled: bool, max_lines: usize) {
        if self.collapsed_tools.enabled != enabled || self.collapsed_tools.max_lines != max_lines {
            self.collapsed_tools.enabled = enabled;
            self.collapsed_tools.max_lines = max_lines;
            self.collapsed_tools.invalidate_layouts();
            self.cache.clear();
            self.live_key = None;
        }
    }

    pub(super) fn collapse_tool_calls_enabled(&self) -> bool {
        self.collapsed_tools.enabled
    }

    pub(super) fn groups_tools(&self) -> bool {
        self.collapsed_tools.enabled && !self.detailed && self.mode == HistoryRenderMode::Rich
    }

    fn pinned_tool_group(&self, cells: &[Arc<dyn HistoryCell>], index: usize) -> bool {
        cells.get(index).is_some_and(|cell| {
            self.snapshot()
                .and_then(|snapshot| snapshot.pinned.get(&EntryKey::cell(cell)))
                .is_some_and(|layout| {
                    layout.row_count() > 0
                        && (layout.disclosure
                            || self.tool_group_kind(cells, index) == Some(GroupKind::Exited))
                })
        })
    }

    fn tool_group_kind(&self, cells: &[Arc<dyn HistoryCell>], index: usize) -> Option<GroupKind> {
        if !self.groups_tools() {
            return None;
        }
        Some(self.collapsed_tools.summary(cells.get(index)?)?.kind())
    }

    fn previous_tool_group_member(
        &self,
        cells: &[Arc<dyn HistoryCell>],
        index: usize,
        kind: GroupKind,
    ) -> Option<usize> {
        if self.pinned_tool_group(cells, index) {
            return None;
        }
        cells[..index]
            .iter()
            .rposition(|cell| !is_hidden_tool_group_detail(cell))
            .filter(|&previous| self.tool_group_kind(cells, previous) == Some(kind))
    }

    pub(super) fn tool_group_start(
        &self,
        cells: &[Arc<dyn HistoryCell>],
        index: usize,
    ) -> Option<usize> {
        let kind = self.tool_group_kind(cells, index)?;
        let mut start = index;
        while let Some(previous) = self.previous_tool_group_member(cells, start, kind) {
            start = previous;
        }
        if start == index && kind == GroupKind::Exited {
            self.tool_group_members(cells, start, kind)?;
        }
        Some(start)
    }

    fn tool_group_end(
        &self,
        cells: &[Arc<dyn HistoryCell>],
        start: usize,
        kind: GroupKind,
    ) -> usize {
        let mut end = start + 1;
        while let Some(cell) = cells.get(end)
            && !self.pinned_tool_group(cells, end)
            && (is_hidden_tool_group_detail(cell) || self.tool_group_kind(cells, end) == Some(kind))
        {
            end += 1;
        }
        end
    }

    fn tool_group_members<'a>(
        &self,
        cells: &'a [Arc<dyn HistoryCell>],
        start: usize,
        kind: GroupKind,
    ) -> Option<&'a [Arc<dyn HistoryCell>]> {
        let end = self.tool_group_end(cells, start, kind);
        let members = &cells[start..end];
        (kind == GroupKind::Routine
            || members
                .iter()
                .skip(1)
                .any(|cell| !is_hidden_tool_group_detail(cell)))
        .then_some(members)
    }

    pub(super) fn tool_group_ids(
        &self,
        cells: &[Arc<dyn HistoryCell>],
        index: usize,
    ) -> Option<Vec<String>> {
        let kind = self.tool_group_kind(cells, index)?;
        if self
            .previous_tool_group_member(cells, index, kind)
            .is_some()
        {
            return Some(Vec::new());
        }
        let members = self.tool_group_members(cells, index, kind)?;
        let header = kind.disclosure_id(cells[index].as_ref())?;
        Some(
            std::iter::once(header)
                .chain(members.iter().flat_map(|cell| cell.activity_ids()))
                .collect(),
        )
    }

    pub(super) fn tool_group_layout(
        &mut self,
        cells: &[Arc<dyn HistoryCell>],
        index: usize,
    ) -> Option<Arc<TextLayout>> {
        let kind = self.tool_group_kind(cells, index)?;
        let width = self.area.width.max(/*other*/ 1);
        // Followers stay in canonical history for full transcripts, search, and pagination.
        if self
            .previous_tool_group_member(cells, index, kind)
            .is_some()
        {
            return Some(Arc::new(TextLayout::new(Vec::new(), width)));
        }
        let slice = (cells.as_ptr() as usize, cells.len());
        let previous = self
            .collapsed_tools
            .layouts
            .get(&index)
            .filter(|entry| entry.slice == slice);
        // A validated prefix can only grow at its right boundary. Reuse its
        // counts and names, but check for new commands or a changed neighbor.
        let (members, mut totals, offset) = if let Some(entry) = previous {
            let end = self.tool_group_end(cells, entry.end - 1, kind);
            if end == entry.end && entry.layout.width == width {
                return Some(Arc::clone(&entry.layout));
            }
            let entry = self.collapsed_tools.layouts.remove(&index)?;
            (&cells[index..end], entry.totals, entry.end - index)
        } else {
            (
                self.tool_group_members(cells, index, kind)?,
                GroupTotals::default(),
                0,
            )
        };
        let header = kind.disclosure_id(cells[index].as_ref())?;
        let expanded = self.disclosure.expanded.contains(&header);
        let GroupTotals {
            summary,
            counted,
            exits,
        } = &mut totals;
        for cell in &members[offset..] {
            match self.collapsed_tools.summary(cell) {
                Some(GroupMember::Routine(member)) => {
                    if member.count_key.is_none_or(|key| counted.insert(key)) {
                        summary.count += member.count;
                        summary.agent_starts += member.agent_starts;
                        summary.agent_completions += member.agent_completions;
                    }
                    summary.running |= member.running;
                    for name in member.names {
                        if !summary.names.contains(&name) {
                            summary.names.push(name);
                        }
                    }
                }
                Some(GroupMember::Exited(label)) => exits.push(label),
                None => {}
            }
        }
        let max_lines = self.collapsed_tools.max_lines;
        let mut lines = match kind {
            GroupKind::Routine => summary_lines(summary, width, expanded, max_lines),
            GroupKind::Exited => {
                let marker = if expanded { "▾" } else { "▸" };
                let header = format!("{marker} {} exited", exits.len());
                summary_header_lines(&header, exits, "; ", width, max_lines)
            }
        };
        if expanded {
            for cell in members {
                lines.extend(cell.compact_hyperlink_lines(width));
            }
        }
        let mut layout = TextLayout::new(lines, width);
        // The summary is itself the focus target; avoid an extra "Show details" row.
        layout.disclosure = true;
        if index > 0 {
            layout = layout.with_leading_separator();
        }
        let layout = Arc::new(layout);
        let sources = if self.snapshot().is_none()
            && !(expanded && summary.running)
            && members
                .iter()
                .all(|cell| cell.has_stable_transcript_height())
        {
            members.iter().map(Arc::downgrade).collect()
        } else {
            Vec::new()
        };
        self.collapsed_tools.layouts.insert(
            index,
            CachedToolLayout {
                end: index + members.len(),
                slice,
                ids: std::iter::once(header)
                    .chain(members.iter().flat_map(|cell| cell.activity_ids()))
                    .collect(),
                totals,
                layout: Arc::clone(&layout),
                sources,
            },
        );
        Some(layout)
    }
}

fn is_hidden_tool_group_detail(cell: &Arc<dyn HistoryCell>) -> bool {
    is_hidden_activity_detail(cell)
        || cell
            .as_any()
            .downcast_ref::<UnifiedExecInteractionCell>()
            .is_some_and(UnifiedExecInteractionCell::is_poll)
}

pub(crate) fn summary_lines(
    summary: &ToolCallSummary,
    width: u16,
    expanded: bool,
    max_lines: usize,
) -> Vec<HyperlinkLine> {
    let marker = if expanded { "▾" } else { "▸" };
    let verb = if summary.running { "Running" } else { "Ran" };
    let noun = if summary.count == 1 {
        "tool call"
    } else {
        "tool calls"
    };
    let mut counts = Vec::new();
    if summary.count > 0 {
        counts.push(format!("{verb} {} {noun}", summary.count));
    }
    if summary.agent_starts > 0 {
        let agents = if summary.agent_starts == 1 {
            "agent"
        } else {
            "agents"
        };
        counts.push(format!("{} {agents} started", summary.agent_starts));
    }
    if summary.agent_completions > 0 {
        counts.push(format!("{} completed", summary.agent_completions));
    }
    let header = format!("{marker} {}", counts.join(" · "));
    summary_header_lines(&header, &summary.names, ", ", width, max_lines)
}

fn summary_header_lines(
    header: &str,
    labels: &[String],
    delimiter: &str,
    width: u16,
    max_lines: usize,
) -> Vec<HyperlinkLine> {
    let max_lines = max_lines.max(/*other*/ 1);
    let mut visible = labels
        .len()
        .min(usize::from(width).saturating_mul(max_lines));
    let text = loop {
        let mut names = labels[..visible].join(delimiter);
        let omitted = labels.len() - visible;
        if omitted > 0 {
            if !names.is_empty() {
                names.push_str(delimiter);
            }
            names.push_str(&format!("+{omitted} more"));
        }
        let text = if names.is_empty() {
            header.to_owned()
        } else {
            format!("{header} ({names})")
        };
        let line = Line::from(text.clone());
        let fits = if max_lines == 1 {
            line.width() <= usize::from(width)
        } else {
            let rows = crate::wrapping::word_wrap_line(&line, width.max(/*other*/ 1) as usize);
            rows.len() <= max_lines
                && rows.iter().all(|row| {
                    crate::line_truncation::line_width(row) <= usize::from(width.max(/*other*/ 1))
                })
        };
        if fits || visible == 0 {
            break text;
        }
        visible -= 1;
    };
    if max_lines == 1 {
        return vec![
            truncate_line_with_ellipsis_if_overflow(Line::from(text).dim(), usize::from(width))
                .into(),
        ];
    }
    let mut lines =
        crate::wrapping::word_wrap_lines([Line::from(text).dim()], width.max(/*other*/ 1) as usize);
    if lines.len() > max_lines {
        lines.truncate(max_lines);
        if let Some(last) = lines.last_mut() {
            // Even the counts can exceed a very narrow budget; mark the clipped header.
            last.spans.push("…".into());
            *last = truncate_line_with_ellipsis_if_overflow(last.clone(), usize::from(width));
        }
    }
    lines.into_iter().map(HyperlinkLine::from).collect()
}

#[cfg(test)]
#[path = "tool_groups_tests.rs"]
pub(super) mod tests;

#[cfg(test)]
#[path = "tool_group_navigation_tests.rs"]
mod navigation_tests;
