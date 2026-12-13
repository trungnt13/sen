//! Code-mode response headers use the host measurement and completed handler timing.
//! Content is already truncated; only the bounded header changes at completion.

use std::fmt::Write;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::PoisonError;
use std::time::Duration;

use codex_protocol::ThreadId;
use codex_protocol::models::FunctionCallOutputContentItem;
use codex_protocol::models::ResponseInputItem;
use codex_tools::WaitReason;
use serde_json::json;

use crate::tools::context::FunctionToolOutput;
use crate::tools::context::ToolOutput;
use crate::tools::context::ToolPayload;

#[derive(Default)]
pub(crate) struct ThreadWaits {
    // Each live call holds its reason until it returns. None groups overflow.
    reasons: Vec<Arc<Option<String>>>,
    pub(crate) interrupted: bool,
    pub(crate) pending: Vec<ThreadId>,
}

impl ThreadWaits {
    pub(crate) fn start(&mut self, reason: &WaitReason) -> Arc<Option<String>> {
        let text = reason.as_str();
        if let Some(entry) = self.reasons.iter().find(|r| r.as_deref() == Some(text)) {
            return Arc::clone(entry);
        }
        let full = self.reasons.len() >= 8;
        if full && let Some(overflow) = self.reasons.iter().find(|r| r.is_none()) {
            return Arc::clone(overflow);
        }
        let entry = Arc::new((!full).then(|| text.to_owned()));
        self.reasons.push(Arc::clone(&entry));
        entry
    }

    pub(super) fn reminder(
        waits: &Mutex<Self>,
        yielded: bool,
        outer: Option<&WaitReason>,
    ) -> Option<String> {
        let mut waits = waits.lock().unwrap_or_else(PoisonError::into_inner);
        if waits.reasons.is_empty() {
            return None;
        }
        let interrupted = std::mem::take(&mut waits.interrupted);
        let pending = std::mem::take(&mut waits.pending);
        let outer = outer.map(WaitReason::as_str).unwrap_or_default();
        let mut omitted = false;
        let mut remaining: usize = 500;
        let mut reasons = Vec::new();
        for entry in &waits.reasons {
            match entry.as_deref() {
                Some("") => (),
                Some(reason) if reason == outer => (),
                Some(reason) => {
                    if let Some(left) = remaining.checked_sub(reason.chars().count()) {
                        remaining = left;
                        reasons.push(reason);
                    } else {
                        omitted = true;
                    }
                }
                None => omitted = true,
            }
        }
        let mut message = if interrupted {
            "New input interrupted codex_app.wait_threads. Check whether it changes the task. A status question alone does not cancel it.".to_string()
        } else {
            "This cell called codex_app.wait_threads.".to_string()
        };
        message.push_str(if yielded {
            " If work should continue, call wait on this running cell before starting another wait."
        } else {
            " Verify each target. If work should continue and remains pending, give a commentary update and call codex_app.wait_threads again with current arguments. Do not infer pending status from poll counts or earlier replies. Unreported targets are unknown."
        });
        if !outer.is_empty() {
            let _ = write!(message, "\nwait reason (quoted): {}", json!(outer));
        }
        if !pending.is_empty() {
            let ids = json!(pending);
            let _ = write!(message, "\nPending thread IDs at last poll: {ids}");
        } else if !yielded && !interrupted {
            message.push_str("\nNo pending thread IDs confirmed by this result. This does not prove all targets finished.");
        }
        if !reasons.is_empty() {
            let reasons = json!(reasons);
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
}

impl CodeModeToolOutput {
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
        }
    }
}

impl ToolOutput for CodeModeToolOutput {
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
