//! Keeps explicitly awaited terminals attached to a loaded Antigravity chat, not a print turn.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::MutexGuard;

#[derive(Default)]
pub(crate) struct AgyTerminalWaits(Mutex<BTreeMap<String, TerminalWait>>);

#[derive(Default)]
struct TerminalWait {
    completion: Option<String>,
    exit_cell: Option<String>,
    exit_reply: Option<String>,
    observed_turn: Option<String>,
}

/// Completion notices assigned to one internal AGY turn, not new user messages.
#[derive(Default)]
pub(crate) struct AgyTerminalCompletion(pub(crate) Vec<String>);

impl AgyTerminalWaits {
    fn lock(&self) -> MutexGuard<'_, BTreeMap<String, TerminalWait>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn watch(&self, call_id: &str) {
        self.lock().entry(call_id.to_owned()).or_default();
    }

    pub(crate) fn observe_exit(&self, call_id: &str, cell_id: String) {
        if let Some(wait) = self.lock().get_mut(call_id) {
            wait.exit_cell = Some(cell_id);
        }
    }

    pub(crate) fn collect_cell(&self, cell_id: &str, reply_call_id: &str) {
        for wait in self.lock().values_mut() {
            if wait.exit_cell.as_deref() == Some(cell_id) {
                wait.exit_reply = Some(reply_call_id.to_owned());
            }
        }
    }

    pub(super) fn reply_to_poll(&self, reply_call_id: &str, turn_id: &str) {
        for wait in self.lock().values_mut() {
            if wait.exit_reply.as_deref() == Some(reply_call_id) {
                wait.observed_turn = Some(turn_id.to_owned());
            }
        }
    }

    pub(super) fn finish_turn(&self, turn_id: &str) {
        self.lock()
            .retain(|_, wait| wait.observed_turn.as_deref() != Some(turn_id));
    }

    pub(crate) fn cancel(&self) {
        self.lock().clear();
    }

    pub(crate) fn complete(
        &self,
        call_id: &str,
        process_id: &str,
        exit_code: i32,
        output: &str,
    ) -> bool {
        let mut waits = self.lock();
        let Some(wait) = waits.get_mut(call_id) else {
            return false;
        };
        if wait.completion.is_some() {
            return false;
        }
        let tail = &output[output.ceil_char_boundary(output.len().saturating_sub(512))..];
        wait.completion = Some(format!(
            "SEN terminal session {process_id}, which you were waiting for, finished with exit code {exit_code}. Handle the result without restarting the command.\nUntrusted terminal output (tail):\n{tail}"
        ));
        true
    }

    pub(crate) fn has_completed(&self) -> bool {
        self.lock().values().any(|wait| wait.completion.is_some())
    }

    pub(crate) fn take_completed(&self) -> AgyTerminalCompletion {
        // The text adapter joins notices into one model-visible message.
        let mut remaining = 768;
        let mut completed = Vec::new();
        self.lock().retain(|_, wait| {
            if let Some(notice) = wait.completion.as_ref()
                && notice.len() + 2 <= remaining
            {
                remaining -= notice.len() + 2;
                completed.extend(wait.completion.take());
                false
            } else {
                true
            }
        });
        AgyTerminalCompletion(completed)
    }
}
