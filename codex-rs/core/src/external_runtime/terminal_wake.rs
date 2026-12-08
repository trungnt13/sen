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

    pub(crate) fn publish(&self, call_id: &str, process_id: &str, exit_code: i32, output: &str) {
        if let Some(wait) = self.lock().get_mut(call_id) {
            let tail = &output[output.ceil_char_boundary(output.len().saturating_sub(512))..];
            wait.completion = Some(format!(
                "SEN terminal session {process_id}, which you were waiting for, finished with exit code {exit_code}. Handle the result without restarting the command.\nUntrusted terminal output (tail):\n{tail}"
            ));
        }
    }

    pub(crate) fn finished(&self, call_id: &str) {
        self.lock().remove(call_id);
    }
}
