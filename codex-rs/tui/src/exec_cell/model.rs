//! Data model for grouped exec-call history cells in the TUI transcript.
//!
//! An `ExecCell` can represent either a single command or an "exploring" group of related read/
//! list/search commands. The chat widget relies on stable `call_id` matching to route progress and
//! end events into the right cell, and it treats "call id not found" as a real signal (for
//! example, an orphan end that should render as a separate history entry).
//! Transcript-only reasoning stays inside exploration groups so it does not split their
//! compact display, while the expanded transcript retains its position between commands.

use std::borrow::Cow;
use std::sync::Arc;
use std::time::Duration;
use std::time::Instant;

use super::command_output_line;
use super::live_output::LiveCommandOutput;
use crate::history_cell::ActivityGroup;
use codex_app_server_protocol::CommandExecutionSource as ExecCommandSource;
use codex_app_server_protocol::CommandExecutionStatus;
use codex_protocol::parse_command::ParsedCommand;
use itertools::Either;

/// Lossless in-memory storage for large finalized output. Never serialized to the protocol.
#[derive(Clone, Debug)]
pub(crate) struct CompressedOutput {
    bytes: Arc<[u8]>,
    text_len: usize,
    line_count: usize,
}

impl CompressedOutput {
    pub(crate) fn new(text: &str) -> Option<Self> {
        let bytes = zstd::bulk::compress(text.as_bytes(), /*level*/ 1).ok()?;
        (bytes.len() + std::mem::size_of::<Self>() < text.len()).then(|| Self {
            bytes: bytes.into(),
            text_len: text.len(),
            line_count: text.lines().count(),
        })
    }

    pub(crate) fn decompress(&self) -> String {
        let text = zstd::bulk::decompress(&self.bytes, self.text_len)
            .ok()
            .and_then(|bytes| String::from_utf8(bytes).ok());
        text.unwrap_or_else(|| {
            tracing::error!("could not decode in-memory command output");
            String::new()
        })
    }
}

#[derive(Clone, Debug)]
enum CompactOutput {
    Plain(Arc<String>),
    Compressed(CompressedOutput),
}

impl From<Arc<String>> for CompactOutput {
    fn from(text: Arc<String>) -> Self {
        if text.len() >= 1024
            && let Some(data) = CompressedOutput::new(&text)
        {
            return Self::Compressed(data);
        }
        Self::Plain(text)
    }
}

/// Iterate an owned decoded string without allocating a line table or copying unread lines.
struct DecodedLines {
    text: String,
    start: usize,
}

impl Iterator for DecodedLines {
    type Item = String;

    fn next(&mut self) -> Option<Self::Item> {
        let raw = self.text[self.start..].split_inclusive('\n').next()?;
        let consumed = raw.len();
        let line = command_output_line(raw.lines().next()?).into_owned();
        self.start += consumed;
        Some(line)
    }
}

impl DoubleEndedIterator for DecodedLines {
    fn next_back(&mut self) -> Option<Self::Item> {
        let raw = self.text[self.start..].split_inclusive('\n').next_back()?;
        let remaining = self.text.len() - raw.len();
        let line = command_output_line(raw.lines().next()?).into_owned();
        self.text.truncate(remaining);
        Some(line)
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct CommandOutput {
    pub(crate) exit_code: i32,
    has_reported_exit_code: bool,
    /// The finalized, interleaved stderr and stdout that replaces any streamed preview.
    aggregated_output: Option<CompactOutput>,
    /// Keep the streaming buffers out of every completed call in long transcripts.
    live_output: Option<Box<LiveCommandOutput>>,
}

impl CommandOutput {
    pub(crate) fn from_execution(
        status: CommandExecutionStatus,
        exit_code: Option<i32>,
        source: ExecCommandSource,
        output: Option<Arc<String>>,
    ) -> Self {
        Self::from_execution_with_compacted(
            status, exit_code, source, output, /*compacted*/ None,
        )
    }

    pub(crate) fn from_execution_with_compacted(
        status: CommandExecutionStatus,
        exit_code: Option<i32>,
        source: ExecCommandSource,
        output: Option<Arc<String>>,
        compacted: Option<CompressedOutput>,
    ) -> Self {
        let reported_exit_code = exit_code;
        let exit_code = if status == CommandExecutionStatus::Completed {
            exit_code.unwrap_or_default()
        } else {
            exit_code.filter(|code| *code != 0).unwrap_or(1)
        };
        Self {
            has_reported_exit_code: reported_exit_code == Some(exit_code)
                && matches!(
                    status,
                    CommandExecutionStatus::Completed | CommandExecutionStatus::Failed
                ),
            exit_code,
            aggregated_output: (source != ExecCommandSource::UnifiedExecInteraction)
                .then(|| {
                    output
                        .map(CompactOutput::from)
                        .or_else(|| compacted.map(CompactOutput::Compressed))
                })
                .flatten(),
            live_output: None,
        }
    }

    pub(crate) fn new(exit_code: i32, aggregated_output: String) -> Self {
        Self {
            exit_code,
            has_reported_exit_code: true,
            aggregated_output: Some(Arc::new(aggregated_output).into()),
            live_output: None,
        }
    }

    fn completed_lines(&self) -> impl DoubleEndedIterator<Item = Cow<'_, str>> {
        let text = match &self.aggregated_output {
            Some(CompactOutput::Compressed(data)) => {
                return Either::Right(
                    DecodedLines {
                        text: data.decompress(),
                        start: 0,
                    }
                    .map(Cow::Owned),
                );
            }
            Some(CompactOutput::Plain(text)) => text.as_str(),
            None => "",
        };
        Either::Left(text.lines().map(command_output_line))
    }

    pub(crate) fn reported_nonzero_exit(&self) -> Option<i32> {
        // Core uses -1 for execution errors without a process exit.
        (self.has_reported_exit_code && !matches!(self.exit_code, 0 | -1)).then_some(self.exit_code)
    }

    /// Returns the total number of logical lines and the number retained for rendering.
    pub(super) fn line_counts(&self) -> (usize, usize) {
        match self.live_output.as_ref() {
            Some(output) => (output.total_lines(), output.retained_lines()),
            None => {
                let total = match &self.aggregated_output {
                    Some(CompactOutput::Compressed(data)) => data.line_count,
                    Some(CompactOutput::Plain(text)) => text.lines().count(),
                    None => 0,
                };
                (total, total)
            }
        }
    }

    /// Returns retained preview lines with reverse traversal for efficient tail rendering.
    pub(super) fn lines(&self) -> impl DoubleEndedIterator<Item = Cow<'_, str>> {
        match self.live_output.as_ref() {
            Some(output) => Either::Left(output.lines()),
            None => Either::Right(self.completed_lines()),
        }
    }

    /// Returns lines for the expanded transcript, including any storage-level omission marker.
    pub(super) fn transcript_lines(&self) -> impl Iterator<Item = Cow<'_, str>> {
        match self.live_output.as_ref() {
            Some(output) => Either::Left(output.transcript_lines()),
            None => Either::Right(self.completed_lines()),
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct ExecCall {
    pub(crate) call_id: String,
    pub(crate) command: Vec<String>,
    pub(crate) parsed: Vec<ParsedCommand>,
    pub(crate) output: Option<CommandOutput>,
    pub(crate) source: ExecCommandSource,
    pub(crate) start_time: Option<Instant>,
    pub(crate) duration: Option<Duration>,
    pub(crate) interaction_input: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct ExecCell {
    pub(crate) group: ActivityGroup<ExecCall>,
    animations_enabled: bool,
}

impl ExecCell {
    pub(crate) fn new(call: ExecCall, animations_enabled: bool) -> Self {
        Self {
            group: ActivityGroup::new(vec![call]),
            animations_enabled,
        }
    }

    pub(crate) fn add_call(
        &mut self,
        call_id: String,
        command: Vec<String>,
        parsed: Vec<ParsedCommand>,
        source: ExecCommandSource,
        interaction_input: Option<String>,
    ) -> bool {
        let call = ExecCall {
            call_id,
            command,
            parsed,
            output: None,
            source,
            start_time: Some(Instant::now()),
            duration: None,
            interaction_input,
        };
        if self.is_exploring_cell() && Self::is_exploring_call(&call) {
            self.group.calls.push(call);
            true
        } else {
            false
        }
    }

    /// Historical grouping uses the same compatibility and failure boundary as live calls.
    pub(crate) fn append_completed(&mut self, mut newer: Self) -> Result<(), Self> {
        if !self.is_exploring_cell() || self.should_flush() || !newer.is_exploring_cell() {
            return Err(newer);
        }
        newer.group.details.prepend(
            std::mem::take(&mut self.group.details),
            self.group.calls.len(),
        );
        self.group.details = newer.group.details;
        self.group.calls.append(&mut newer.group.calls);
        Ok(())
    }

    /// Preserve live clocks and pending output when a validated older page extends exploration.
    pub(crate) fn prepend(&mut self, older: Self) {
        self.group.prepend(older.group);
    }

    /// Marks the most recently matching call as finished and returns whether a call was found.
    ///
    /// Callers should treat `false` as a routing mismatch rather than silently ignoring it. The
    /// chat widget uses that signal to avoid attaching an orphan `exec_end` event to an unrelated
    /// active exploring cell, which would incorrectly collapse two transcript entries together.
    pub(crate) fn complete_call(
        &mut self,
        call_id: &str,
        output: CommandOutput,
        duration: Duration,
    ) -> bool {
        let Some(call) = self
            .group
            .calls
            .iter_mut()
            .rev()
            .find(|c| c.call_id == call_id)
        else {
            return false;
        };
        call.output = Some(output);
        call.duration = Some(duration);
        call.start_time = None;
        true
    }

    pub(crate) fn should_flush(&self) -> bool {
        // Exploration stays open for adjacent calls, including after a failed read/list/search.
        !self.is_exploring_cell() && self.group.calls.iter().all(|c| c.duration.is_some())
    }

    pub(crate) fn mark_failed(&mut self) {
        for call in self.group.calls.iter_mut() {
            // Unified exec processes survive turn interruption and report their own exit.
            if call.duration.is_none() && call.source != ExecCommandSource::UnifiedExecStartup {
                let elapsed = call
                    .start_time
                    .map(|st| st.elapsed())
                    .unwrap_or_else(|| Duration::from_millis(0));
                call.start_time = None;
                call.duration = Some(elapsed);
                call.output
                    .get_or_insert_with(CommandOutput::default)
                    .exit_code = 1;
            }
        }
    }

    pub(crate) fn is_exploring_cell(&self) -> bool {
        self.group.calls.iter().all(Self::is_exploring_call)
    }

    pub(crate) fn is_active(&self) -> bool {
        self.group.calls.iter().any(|c| c.duration.is_none())
    }

    pub(crate) fn active_start_time(&self) -> Option<Instant> {
        self.group
            .calls
            .iter()
            .find(|c| c.duration.is_none())
            .and_then(|c| c.start_time)
    }

    pub(crate) fn animations_enabled(&self) -> bool {
        self.animations_enabled
    }

    pub(crate) fn freeze_snapshot(&mut self) {
        self.animations_enabled = false;
    }

    pub(crate) fn iter_calls(&self) -> impl Iterator<Item = &ExecCall> {
        self.group.calls.iter()
    }

    pub(crate) fn append_output(&mut self, call_id: &str, chunk: &str) -> bool {
        if chunk.is_empty() {
            return false;
        }
        let Some(call) = self
            .group
            .calls
            .iter_mut()
            .rev()
            .find(|c| c.call_id == call_id)
        else {
            return false;
        };
        let output = call.output.get_or_insert_with(CommandOutput::default);
        output.live_output.get_or_insert_default().push_str(chunk);
        true
    }

    pub(super) fn is_exploring_call(call: &ExecCall) -> bool {
        !matches!(call.source, ExecCommandSource::UserShell)
            && !call.parsed.is_empty()
            && call.parsed.iter().all(|p| {
                matches!(
                    p,
                    ParsedCommand::Read { .. }
                        | ParsedCommand::ListFiles { .. }
                        | ParsedCommand::Search { .. }
                )
            })
    }
}

impl ExecCall {
    pub(crate) fn is_user_shell_command(&self) -> bool {
        matches!(self.source, ExecCommandSource::UserShell)
    }

    pub(crate) fn is_unified_exec_interaction(&self) -> bool {
        matches!(self.source, ExecCommandSource::UnifiedExecInteraction)
    }
}
