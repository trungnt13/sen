//! Code-mode response headers use the host measurement and completed handler timing.
//! Content is already truncated; only the bounded header changes at completion.

use std::sync::Arc;
use std::sync::Mutex;
use std::sync::PoisonError;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::time::Duration;

use codex_protocol::ThreadId;
use codex_protocol::models::FunctionCallOutputContentItem;
use codex_protocol::models::ResponseInputItem;
use codex_tools::WaitReason;

use super::delegate::CellState;
use crate::tools::context::FunctionToolOutput;
use crate::tools::context::ToolOutput;
use crate::tools::context::ToolPayload;

/// The cell and each outstanding call share one entry per distinct reason.
pub(crate) struct ThreadWait {
    // Overflow calls share a single entry without retaining their text.
    pub(super) reason: Option<String>,
    pub(crate) interrupted: AtomicBool,
    // Shared across reasons so a later poll can supersede an earlier one.
    pub(crate) pending: Arc<Mutex<Vec<ThreadId>>>,
}

pub(super) struct CodeModeToolOutput {
    output: FunctionToolOutput,
    status: String,
    host_duration: Option<Duration>,
}

impl CodeModeToolOutput {
    pub(super) fn thread_wait_reminder(
        state: &CellState,
        yielded: bool,
        outer: Option<&WaitReason>,
    ) -> Option<String> {
        let ready = state.borrow();
        let mut waits = ready
            .as_ref()?
            .waits
            .get()?
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let pending = std::mem::take(
            &mut *waits
                .first()?
                .pending
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        );
        let mut interrupted = false;
        let mut omitted = false;
        let mut remaining = 500;
        let mut reasons = Vec::new();
        waits.retain(|wait| {
            // Only a live call can own another reference while the cell lock is held.
            let active = Arc::strong_count(wait) > 1;
            interrupted |= wait.interrupted.swap(false, Ordering::Acquire);
            if let Some(reason) = &wait.reason {
                if !reason.is_empty() && outer.is_none_or(|r| r.as_str() != reason) {
                    let len = reason.chars().count();
                    if len <= remaining {
                        remaining -= len;
                        reasons.push(serde_json::json!(reason));
                    } else {
                        omitted = true;
                    }
                }
            } else {
                omitted = true;
            }
            active
        });
        drop(waits);
        let mut message = if interrupted {
            "New input interrupted codex_app.wait_threads. Check whether it changes the task. A status question alone does not cancel it.".to_string()
        } else {
            "This cell called codex_app.wait_threads.".to_string()
        };
        message.push_str(if yielded {
            " If work should continue, call wait on this running cell before starting another wait."
        } else {
            " Verify each target. If work should continue and remains pending, give a commentary update and call codex_app.wait_threads again with current arguments."
        });
        if !yielded {
            message.push_str(" Do not infer pending status from poll counts or earlier replies. Unreported targets are unknown.");
        }
        if let Some(reason) = outer
            && !reason.as_str().is_empty()
        {
            message.push_str(&format!(
                "\nwait reason (quoted): {}",
                serde_json::json!(reason.as_str())
            ));
        }
        if !pending.is_empty() {
            message.push_str(&format!(
                "\nPending thread IDs at last poll: {}",
                serde_json::json!(pending)
            ));
        } else if !yielded && !interrupted {
            message.push_str("\nNo pending thread IDs confirmed by this result. This does not prove all targets finished.");
        }
        if !reasons.is_empty() {
            message.push_str(&format!(
                "\nThread wait reasons (quoted): {}",
                serde_json::Value::Array(reasons)
            ));
        }
        if omitted {
            message.push_str("\nAdditional wait reasons omitted.");
        }
        Some(message)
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
