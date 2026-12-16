//! Opt-in fixtures for the external Divan benchmark, not a stable TUI API.

use crate::exec_cell::CommandOutput;
use crate::exec_cell::new_active_exec_command;
use crate::history_cell::AgentMarkdownCell;
use crate::history_cell::HistoryCell;
use crate::history_cell::HistoryRenderMode;
use crate::transcript_view::TranscriptView;
use codex_app_server_protocol::CommandExecutionSource;
use codex_app_server_protocol::CommandExecutionStatus;
use ratatui::buffer::Buffer;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

pub use crate::custom_terminal::bench_diff;

const MARKDOWN: &str = "A **summary** of the `just check` results. The dependency was rebuilt with the new configuration and diagnostics remained available in the command output.\n\n- Build completed\n- Unit checks passed\n\n```rust\nlet mut output = Vec::new();\noutput.push(\"hello\");\n```\n";

/// Use a repeatable palette without probing the benchmark runner's terminal.
pub fn init_terminal_palette() {
    #[cfg(any(unix, windows))]
    crate::terminal_palette::set_default_colors(Some(crate::terminal_palette::DefaultColors {
        fg: Some((205, 214, 244)),
        bg: (30, 30, 46),
    }));
}

pub struct TranscriptFixture {
    view: TranscriptView,
    cells: Vec<Arc<dyn HistoryCell>>,
}

impl TranscriptFixture {
    pub fn new(count: usize) -> Self {
        let cells = (0..count)
            .map(|index| {
                Arc::new(AgentMarkdownCell::new_with_inline_visualizations(
                    format!("## Reply {index}\n\n{MARKDOWN}"),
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

    pub fn push_expanded_command(&mut self, output: String) {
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
            CommandOutput::from_execution(
                CommandExecutionStatus::Completed,
                /*exit_code*/ Some(0),
                CommandExecutionSource::Agent,
                /*output*/ Some(Arc::new(output)),
            ),
            Duration::ZERO,
        ));
        self.cells.push(Arc::new(command));
        self.view
            .set_presentation(/*detailed*/ true, HistoryRenderMode::Rich);
    }

    pub fn paint(&mut self, frame: &mut Buffer) {
        self.view.render(frame.area, frame, &self.cells);
    }
}
