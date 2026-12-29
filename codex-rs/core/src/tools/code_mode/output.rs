//! Code-mode response headers use the host measurement and completed handler timing.
//! Content is already truncated; only the bounded header changes at completion.

use std::fmt::Write;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::PoisonError;
use std::time::Duration;

use codex_code_mode::RuntimeResponse;
use codex_protocol::ThreadId;
use codex_protocol::items::MemoReceipt;
use codex_protocol::models::FunctionCallOutputContentItem;
use codex_protocol::models::ResponseInputItem;
use codex_tools::WaitReason;
use serde_json::json;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::session::InputQueueActivity;
use crate::session::step_context::StepContext;
use crate::tools::context::FunctionToolOutput;
use crate::tools::context::ToolOutput;
use crate::tools::context::ToolPayload;

/// Generated guidance carried to AGY's callback, separate from the script's output.
pub(crate) struct AgySteerReminder(pub(crate) String);

pub(super) fn observation_reminder(
    waits: Option<&Mutex<CellWaits>>,
    response: &RuntimeResponse,
    step: &StepContext,
    reason: Option<&WaitReason>,
) -> Option<String> {
    let thread_reminder = waits.and_then(|waits| {
        CellWaits::reminder(waits, response, super::thread_wait_preempt(step), reason)
    });
    if let RuntimeResponse::Yielded { cell_id, .. } = response
        && step
            .preempt
            .as_ref()
            .is_some_and(CancellationToken::is_cancelled)
    {
        let id = json!(cell_id.as_str());
        let mut message = format!(
            "New input arrived while observing Code Mode cell {id}. If the task should continue, give any  update as commentary, then call wait with cell_id {id} and a reason. Do not start the script again or finish the turn before collecting the result. Respect requests to stop, pause, or change the task."
        );
        if let Some(thread_reminder) = thread_reminder {
            message.push_str("\n\n");
            message.push_str(&thread_reminder);
        } else if let Some(reason) = reason {
            reason.append_context(&mut message, "\n\nReason for waiting (quoted context)");
        }
        if super::is_agy(&step.settings.model_info) {
            // AGY can only receive the input through the tool callback. Render
            // this guidance there if the mailbox actually attaches the input.
            step.extension_data.insert(AgySteerReminder(message));
            None
        } else {
            Some(message)
        }
    } else {
        thread_reminder
    }
}

#[derive(Default)]
pub(crate) struct CellWaits {
    /// A result collected by `exec` or `wait` must not make its own save stale.
    pub(super) last_memo_save: Option<String>,
    pub(super) memo_receipts: Vec<MemoReceipt>,
    pub(super) pending_nested_calls: usize,
    pub(super) ran_memento: bool,
    pub(super) ran_other_tool: bool,
    /// Active terminal and agent waits. Terminal waits carry their process ID.
    pub(super) collectors: Vec<(CancellationToken, Option<i32>)>,
    // Each live call holds its reason until it returns. None groups overflow.
    reasons: Vec<Arc<Option<WaitReason>>>,
    interrupt: Option<CancellationToken>,
    pub(crate) pending: Vec<ThreadId>,
    /// The input already reported by an agent wait, and how long to hold a repeated report.
    pub(crate) reported_input: Option<(watch::Receiver<InputQueueActivity>, Duration)>,
}

impl CellWaits {
    // The collector owns its guard through completion, interruption or cancellation.
    pub(crate) fn track_collector(
        &mut self,
        process_id: Option<i32>,
    ) -> tokio_util::sync::DropGuard {
        self.collectors.retain(|(done, _)| !done.is_cancelled());
        let done = CancellationToken::new();
        self.collectors.push((done.clone(), process_id));
        done.drop_guard()
    }

    pub(crate) fn start(
        &mut self,
        reason: &WaitReason,
    ) -> (Arc<Option<WaitReason>>, CancellationToken) {
        let signal = self.interrupt.get_or_insert_default().clone();
        for entry in &self.reasons {
            if matches!(entry.as_ref(), Some(r) if r == reason) {
                return (Arc::clone(entry), signal);
            }
        }
        let full = self.reasons.len() >= 8;
        if full && let Some(overflow) = self.reasons.iter().find(|r| r.is_none()) {
            return (Arc::clone(overflow), signal);
        }
        let entry = Arc::new((!full).then(|| reason.clone()));
        self.reasons.push(Arc::clone(&entry));
        (entry, signal)
    }

    fn reminder(
        waits: &Mutex<Self>,
        response: &RuntimeResponse,
        preempt: Option<&CancellationToken>,
        outer: Option<&WaitReason>,
    ) -> Option<String> {
        let yielded = matches!(response, RuntimeResponse::Yielded { .. });
        let mut waits = waits.lock().unwrap_or_else(PoisonError::into_inner);
        if waits.reasons.is_empty() || matches!(response, RuntimeResponse::Terminated { .. }) {
            return None;
        }
        // Each observer can interrupt the outstanding calls once. Later calls
        // in this same cell must not inherit the cancelled signal.
        let interrupted = yielded
            && preempt.is_some_and(CancellationToken::is_cancelled)
            && waits
                .reasons
                .iter()
                .any(|entry| Arc::strong_count(entry) > 1);
        if interrupted && let Some(signal) = waits.interrupt.take() {
            signal.cancel();
        }
        let pending = std::mem::take(&mut waits.pending);
        let start = if interrupted {
            "New input interrupted codex_app.wait_threads. Check whether it changes the task. A status question alone does not cancel it."
        } else {
            "This cell called codex_app.wait_threads."
        };
        let next = if yielded {
            " If work should continue, call wait on this running cell before starting another wait."
        } else {
            " Verify each target. If work should continue and remains pending, give a commentary update and call codex_app.wait_threads again with current arguments. Do not infer pending status from poll counts or earlier replies. Unreported targets are unknown."
        };
        let mut message = format!("{start}{next}");
        let mut bytes = WaitReason::THREAD_CONTEXT_BYTES;
        if let Some(reason) = outer {
            reason
                .thread_context(&mut bytes)
                .append_context(&mut message, "\nwait reason (quoted)");
        }
        if !pending.is_empty() {
            let ids = json!(pending);
            let _ = write!(message, "\nPending thread IDs at last poll: {ids}");
        } else if !yielded && !interrupted {
            message.push_str("\nNo pending thread IDs confirmed by this result. This does not prove all targets finished.");
        }
        let mut remaining = WaitReason::MAX_CHARS;
        let mut reasons = Vec::new();
        let mut omitted = false;
        for entry in &waits.reasons {
            match entry.as_ref() {
                Some(reason) if Some(reason) == outer => (),
                Some(reason)
                    if bytes > 0
                        && let Some(left) = remaining.checked_sub(reason.len_chars()) =>
                {
                    remaining = left;
                    reasons.extend(reason.thread_context(&mut bytes).quoted());
                }
                _ => omitted = true,
            }
        }
        if !reasons.is_empty() {
            let reasons = serde_json::Value::Array(reasons);
            let _ = write!(message, "\nThread wait reasons (quoted): {reasons}");
        }
        if omitted {
            message.push_str("\nAdditional wait reasons omitted.");
        }
        waits.reasons.retain(|entry| Arc::strong_count(entry) > 1);
        Some(message)
    }
}

pub(super) struct CodeModeToolOutput {
    output: FunctionToolOutput,
    status: String,
    host_duration: Option<Duration>,
    pub(super) completed: bool,
    pub(super) waited_exec: Option<String>,
    observed_memo_save: Option<String>,
    memento_only_observation: bool,
    memo_receipts: Vec<MemoReceipt>,
}

impl CodeModeToolOutput {
    #[tracing::instrument(level = "trace", skip_all)]
    pub(super) async fn collect_memo_receipts(
        &mut self,
        waits: &Mutex<CellWaits>,
        session: &crate::session::session::Session,
    ) {
        {
            let mut waits = waits.lock().unwrap_or_else(PoisonError::into_inner);
            // A yielded cell can still be running work after writing the note.
            if self.completed && waits.pending_nested_calls == 0 {
                self.observed_memo_save.clone_from(&waits.last_memo_save);
            }
            self.memo_receipts = std::mem::take(&mut waits.memo_receipts);
            // The first item is the host header. Keep any script-emitted text or media.
            self.memento_only_observation =
                waits.ran_memento && !waits.ran_other_tool && self.output.body.len() == 1;
        }
        // Preserve the receipt for audit, but never let a delayed observation
        // of an overwritten save restart the automatic retry allowance.
        if self.observed_memo_save.is_some()
            && !session
                .checkpoint_matches(self.observed_memo_save.as_deref())
                .await
        {
            self.observed_memo_save = None;
        }
    }

    pub(super) fn append_wait_reminder(&mut self, reminder: String) {
        self.output
            .body
            .push(FunctionCallOutputContentItem::InputText { text: reminder });
    }

    pub(super) fn new(
        mut output: FunctionToolOutput,
        status: String,
        wall_time: Duration,
        host_duration: Option<Duration>,
    ) -> Self {
        // Use the host-only header when overhead is hidden or host timing is unavailable.
        let wall_time_seconds = (wall_time.as_secs_f32() * 10.0).round() / 10.0;
        output.body.insert(
            /*index*/ 0,
            FunctionCallOutputContentItem::InputText {
                text: format!("{status}\nWall time {wall_time_seconds:.1} seconds\nOutput:\n"),
            },
        );
        Self {
            output,
            status,
            host_duration,
            completed: false,
            waited_exec: None,
            observed_memo_save: None,
            memento_only_observation: false,
            memo_receipts: Vec::new(),
        }
    }
}

impl ToolOutput for CodeModeToolOutput {
    fn memento_only_observation(&self) -> bool {
        self.memento_only_observation
    }

    fn take_memo_receipts(&mut self) -> Vec<MemoReceipt> {
        std::mem::take(&mut self.memo_receipts)
    }

    fn waited_exec(&self) -> Option<&str> {
        self.waited_exec.as_deref()
    }

    fn observed_memo_save(&self) -> Option<&str> {
        self.observed_memo_save.as_deref()
    }

    fn fallback_token_limit_override(&self) -> Option<usize> {
        let limit = self.output.fallback_token_limit_override()?;
        // Measure the final text, including host loss notices and the timing
        // header. Mixed media still needs history's own admission accounting.
        let mut tokens = 0;
        let mut bytes = 0;
        for item in &self.output.body {
            let FunctionCallOutputContentItem::InputText { text } = item else {
                return Some(limit);
            };
            bytes += text.len();
            tokens += codex_utils_output_truncation::approx_token_count(text);
        }
        // Per-item rounding alone is not header overhead. Leave fragmented
        // output to the normal history cap when the rendered bytes fit.
        if bytes <= codex_utils_output_truncation::approx_bytes_for_tokens(limit) {
            return Some(limit);
        }
        Some(limit.max(tokens))
    }

    fn output_budget_applied(&self) -> bool {
        true
    }

    fn log_output(&self) -> String {
        self.output.log_output()
    }

    fn success_for_logging(&self) -> bool {
        self.output.success_for_logging()
    }

    fn set_handler_duration_ms(&mut self, handler_duration_ms: u64) {
        let Some(host_duration) = self.host_duration else {
            return;
        };
        let total_seconds = handler_duration_ms as f64 / 1_000.0;
        let host_seconds = host_duration.as_secs_f64();
        // Match the logged measurements before rounding. Millisecond quantization of the
        // outer measurement can legitimately produce a small negative difference.
        let overhead_seconds = total_seconds - host_seconds;
        let status = &self.status;
        // The constructor owns this slot; script text and media stay untouched.
        self.output.body[0] = FunctionCallOutputContentItem::InputText {
            text: format!(
                "{status}\nWall time {total_seconds:.3} seconds (code-mode {host_seconds:.3} seconds; overhead {overhead_seconds:.3} seconds)\nOutput:\n"
            ),
        };
    }

    fn to_response_item(&self, call_id: &str, payload: &ToolPayload) -> ResponseInputItem {
        self.output.to_response_item(call_id, payload)
    }
}

#[cfg(test)]
#[path = "output_tests.rs"]
mod tests;
