//! Adapters for the external Divan target, not part of the stable TUI API.

use crate::custom_terminal;
use crate::diff_model::FileChange;
use crate::diff_render::create_diff_summary;
use crate::exec_cell::CommandOutput;
use crate::exec_cell::new_active_exec_command;
use crate::history_cell::AgentMarkdownCell;
use crate::history_cell::HistoryCell;
use crate::history_cell::HistoryRenderMode;
use crate::history_cell::StreamingAgentTailCell;
use crate::markdown_render::ListSpacing;
use crate::render::highlight;
use crate::render::highlight::StreamingCodeHighlighter;
use crate::streaming::controller::StreamController;
use crate::transcript_view::TranscriptView;
use codex_app_server_protocol::CommandExecutionSource;
use crossterm::event::KeyCode;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::text::Line;
use std::collections::HashMap;
use std::fmt::Debug;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

/// Use a fixed dark palette without probing the benchmark runner's terminal.
pub fn init_terminal_palette() {
    #[cfg(any(unix, windows))]
    crate::terminal_palette::set_default_colors(Some(crate::terminal_palette::DefaultColors {
        fg: Some((205, 214, 244)),
        bg: (30, 30, 46),
    }));
}

pub fn diff_buffers(before: &Buffer, after: &Buffer) -> impl Debug {
    custom_terminal::diff_buffers(before, after)
}

pub fn highlight_code(code: &str, language: &str) -> Vec<Line<'static>> {
    highlight::highlight_code_to_lines(code, language)
}

pub struct StreamingHighlightFixture(StreamingCodeHighlighter);

impl StreamingHighlightFixture {
    pub fn new(prefix: &str, language: &str) -> Option<Self> {
        StreamingCodeHighlighter::new(prefix, language, highlight::syntax_theme_revision())
            .map(Self)
    }

    pub fn append(self, delta: &str) -> Option<(Self, Vec<Line<'static>>)> {
        self.0
            .append(delta)
            .map(|(state, lines)| (Self(state), lines))
    }
}

pub struct DiffFixture(HashMap<PathBuf, FileChange>);

impl DiffFixture {
    pub fn new(unified_diff: String) -> Self {
        Self(HashMap::from([(
            PathBuf::from("src/config.rs"),
            FileChange::Update {
                unified_diff,
                move_path: None,
            },
        )]))
    }

    pub fn render(&self, width: u16) -> Vec<Line<'static>> {
        create_diff_summary(&self.0, Path::new("."), usize::from(width))
    }
}

#[derive(Default)]
pub struct TranscriptFixture {
    view: TranscriptView,
    cells: Vec<Arc<dyn HistoryCell>>,
}

impl TranscriptFixture {
    pub fn markdown(count: usize, input: &str) -> Self {
        let cells = (0..count)
            .map(|index| {
                Arc::new(AgentMarkdownCell::new_with_inline_visualizations(
                    format!("## Reply {index}\n\n{input}"),
                    Path::new("."),
                    /*inline_visualization_context*/ None,
                )) as Arc<dyn HistoryCell>
            })
            .collect();
        Self {
            view: TranscriptView::default(),
            cells,
        }
    }

    pub fn push_command(&mut self, output: String) {
        let mut command = new_active_exec_command(
            "command".into(),
            vec!["just".into(), "check".into()],
            Vec::new(),
            CommandExecutionSource::Agent,
            /*interaction_input*/ None,
            /*animations_enabled*/ false,
        );
        assert!(command.complete_call(
            "command",
            CommandOutput::new(/*exit_code*/ 0, output),
            Duration::ZERO,
        ));
        self.cells.push(Arc::new(command));
    }

    pub fn show_command_details(&mut self) {
        self.view
            .set_presentation(/*detailed*/ true, HistoryRenderMode::Rich);
    }

    pub fn paint(&mut self, area: Rect, buffer: &mut Buffer) {
        self.view.render(area, buffer, &self.cells);
    }

    pub fn scroll(&mut self, rows: isize) {
        self.view.scroll(&self.cells, rows);
    }

    pub fn select(&mut self, key: KeyCode) -> bool {
        self.view.begin_select_mode(&self.cells)
            && self
                .view
                .handle_select_mode_key(key.into(), &self.cells)
                .is_some()
    }
}

pub struct TranscriptStream {
    controller: StreamController,
    width: u16,
}

impl TranscriptStream {
    pub fn new(width: u16) -> Self {
        Self {
            controller: StreamController::new_with_inline_visualizations(
                crate::width::usable_content_width_u16(width, /*reserved_cols*/ 2),
                Path::new("."),
                HistoryRenderMode::Rich,
                /*inline_visualization_context*/ None,
            )
            .with_list_spacing(ListSpacing::Compact),
            width,
        }
    }

    pub fn append(&mut self, transcript: &mut TranscriptFixture, delta: &str) {
        self.controller.push(delta);
        let (committed, _) = self
            .controller
            .on_commit_tick_batch(self.controller.queued_lines());
        if let Some(cell) = committed {
            transcript.cells.push(Arc::from(cell));
        }
        let lines = self.controller.current_tail_lines();
        transcript
            .view
            .sync_live_tail(self.width, /*key*/ None, |width| {
                (!lines.is_empty()).then(|| {
                    StreamingAgentTailCell::new(lines, self.controller.tail_starts_stream())
                        .transcript_hyperlink_lines(width)
                })
            });
    }
}
