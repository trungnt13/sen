//! Keeps explicitly awaited terminals attached to a loaded Antigravity chat, not a print turn.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::MutexGuard;
use tokio_util::sync::CancellationToken;

#[derive(Default)]
pub(crate) struct AgyTerminalWaits(Mutex<BTreeMap<String, TerminalWait>>);

#[derive(Default)]
struct TerminalWait {
    cancel: CancellationToken,
    completion: Option<String>,
    offered_in_turn: Option<String>,
    received: bool,
}

impl Drop for TerminalWait {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

impl AgyTerminalWaits {
    fn lock(&self) -> MutexGuard<'_, BTreeMap<String, TerminalWait>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn watch(&self, call_id: &str) {
        self.lock().entry(call_id.to_owned()).or_default();
    }

    pub(crate) fn cancel(&self) {
        self.lock().clear();
    }

    pub(crate) fn completion(&self, call_id: &str) -> Option<(CancellationToken, String)> {
        let waits = self.lock();
        let wait = waits.get(call_id)?;
        Some((wait.cancel.clone(), wait.completion.clone()?))
    }

    pub(super) fn offer_ready(&self, turn_id: &str) -> Vec<String> {
        // Bound added model context separately from the bridge's transport limit.
        let mut remaining = 900_usize;
        let mut notices = Vec::new();
        for wait in self.lock().values_mut() {
            if wait.offered_in_turn.as_deref() != Some(turn_id)
                && let Some(notice) = &wait.completion
            {
                let Some(budget) = remaining.checked_sub(notice.len()) else {
                    break;
                };
                remaining = budget;
                wait.offered_in_turn = Some(turn_id.to_owned());
                wait.received = false;
                notices.push(notice.clone());
            }
        }
        notices
    }

    pub(super) fn record_received(&self, turn_id: &str, output: &str) {
        for wait in self.lock().values_mut() {
            if wait.offered_in_turn.as_deref() == Some(turn_id)
                && let Some(notice) = &wait.completion
                && output.contains(notice.trim_end())
            {
                wait.received = true;
            }
        }
    }

    pub(super) fn finish_delivery(&self, turn_id: &str) {
        self.lock()
            .retain(|_, wait| !(wait.offered_in_turn.as_deref() == Some(turn_id) && wait.received));
    }

    pub(crate) fn publish(&self, call_id: &str, process_id: &str, exit_code: i32, output: &str) {
        if let Some(wait) = self.lock().get_mut(call_id) {
            let tail = &output[output.ceil_char_boundary(output.len().saturating_sub(512))..];
            let completion = format!(
                "SEN terminal session {process_id}, which you were waiting for, finished with exit code {exit_code}. Handle the result without restarting the command.\nUntrusted terminal output (tail):\n{tail}"
            );
            if wait.completion.as_deref() != Some(completion.as_str()) {
                wait.completion = Some(completion);
                wait.offered_in_turn = None;
                wait.received = false;
            }
        }
    }

    pub(crate) fn finished(&self, call_id: &str) {
        self.lock().remove(call_id);
    }
}
