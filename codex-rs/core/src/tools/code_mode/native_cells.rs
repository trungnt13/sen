//! Yielded native cells must be closed before their bridge turn loses tool authority.

use std::collections::BTreeSet;
use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::PoisonError;

use codex_code_mode::CellId;
use codex_code_mode::FunctionCallOutputContentItem;
use codex_code_mode::RuntimeResponse;
use codex_code_mode::WaitOutcome;
use codex_protocol::ContextWindowId;
use codex_protocol::models::PermissionProfile;
use codex_protocol::protocol::TurnEnvironmentSelection;
use futures::StreamExt;
use futures::stream::FuturesUnordered;

use super::CodeModeService;
use crate::session::session::Session;
use crate::session::step_context::StepContext;

const MAX_RETAINED_CELLS: usize = 8;
const MAX_RETAINED_BYTES: usize = 1024 * 1024;

#[derive(PartialEq)]
pub(crate) struct NativeCellScope {
    window: ContextWindowId,
    model: String,
    environments: Vec<TurnEnvironmentSelection>,
    permissions: PermissionProfile,
}

impl NativeCellScope {
    #[tracing::instrument(level = "trace", skip_all)]
    pub(crate) async fn capture(session: &Session, step: &StepContext) -> Self {
        Self {
            window: session.current_window().await.2,
            model: step.settings.model_info.slug.clone(),
            environments: step.environments.all_selections(),
            permissions: step
                .turn
                .permission_profile_for_environments(&step.environments),
        }
    }
}

pub(crate) struct NativeCellObservations {
    pub(crate) scope: NativeCellScope,
    // Host dispatch can close when a cell finishes, before the model collects its result.
    pending: Mutex<Vec<CellId>>,
    // Only the most recent uncollected batch stays recoverable in the warm native bridge.
    retained: Mutex<HashMap<CellId, RetainedCell>>,
}

pub(super) struct RetainedCell {
    pub(super) response: RuntimeResponse,
    pub(super) terminal_ids: Vec<i32>,
}

impl NativeCellObservations {
    pub(crate) fn new(scope: NativeCellScope) -> Self {
        Self {
            scope,
            pending: Mutex::default(),
            retained: Mutex::default(),
        }
    }

    pub(super) fn observe(&self, cell_id: &CellId, yielded: bool) {
        let mut pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
        if yielded {
            if !pending.contains(cell_id) {
                pending.push(cell_id.clone());
            }
        } else {
            pending.retain(|id| id != cell_id);
        }
    }

    pub(super) fn take_retained(&self, cell_id: &CellId) -> Option<RetainedCell> {
        self.retained
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(cell_id)
    }

    #[tracing::instrument(level = "trace", skip_all, err)]
    pub(crate) async fn close(
        &self,
        code_mode: &CodeModeService,
        retain_results: bool,
    ) -> Result<Option<String>, String> {
        let pending =
            std::mem::take(&mut *self.pending.lock().unwrap_or_else(PoisonError::into_inner));
        let count = pending.len();
        if !retain_results || count == 0 {
            return code_mode.drain_active_cells().await.map(|()| None);
        }
        let mut cells: HashMap<_, _> = code_mode
            .dispatch_broker
            .active_cell_ids()
            .into_iter()
            .map(|cell_id| (cell_id, false))
            .collect();
        cells.extend(pending.into_iter().map(|cell_id| (cell_id, true)));
        let mut retained = HashMap::new();
        let mut closed = Vec::new();
        let mut terminal_ids = BTreeSet::new();
        let mut remaining = MAX_RETAINED_BYTES;
        let mut settlements: FuturesUnordered<_> = cells
            .into_iter()
            .map(|(cell_id, observed)| async move {
                let terminals = observed
                    .then(|| code_mode.dispatch_broker.yielded_cell(&cell_id))
                    .flatten()
                    .map_or_else(Vec::new, |cell| {
                        let waits = cell.waits.lock().unwrap_or_else(PoisonError::into_inner);
                        waits
                            .collectors
                            .iter()
                            .filter_map(|(done, process)| process.filter(|_| !done.is_cancelled()))
                            .collect::<Vec<_>>()
                    });
                let response = code_mode.terminate(cell_id.clone().into()).await?;
                code_mode.finish_cell_dispatch(&cell_id);
                Ok::<_, String>(observed.then_some((cell_id, response, terminals)))
            })
            .collect();
        let mut failure = None;
        while let Some(settlement) = settlements.next().await {
            let (cell_id, response, terminals) = match settlement {
                Ok(Some(observation)) => observation,
                Ok(None) => continue,
                Err(error) => {
                    failure.get_or_insert(error);
                    continue;
                }
            };
            terminal_ids.extend(terminals.iter().copied());
            let WaitOutcome::LiveCell(mut response) = response else {
                continue;
            };
            let (items, error_bytes, status, duration) = match &mut response {
                RuntimeResponse::Result {
                    content_items,
                    error_text,
                    code_mode_host_duration,
                    ..
                } => (
                    content_items,
                    error_text.as_ref().map_or(0, String::len),
                    if error_text.is_some() {
                        "failed"
                    } else {
                        "completed"
                    },
                    code_mode_host_duration,
                ),
                RuntimeResponse::Terminated {
                    content_items,
                    code_mode_host_duration,
                    ..
                } => (content_items, 0, "stopped", code_mode_host_duration),
                RuntimeResponse::Yielded { .. } => {
                    failure.get_or_insert_with(|| {
                        "Code Mode yielded during native turn cleanup".to_string()
                    });
                    continue;
                }
            };
            let bytes = items.iter().fold(error_bytes, |total, item| {
                total
                    .saturating_add(std::mem::size_of::<FunctionCallOutputContentItem>())
                    .saturating_add(match item {
                        FunctionCallOutputContentItem::InputText { text } => text.len(),
                        FunctionCallOutputContentItem::InputImage { image_url, .. } => {
                            image_url.len()
                        }
                        FunctionCallOutputContentItem::InputAudio { audio_url } => audio_url.len(),
                    })
            });
            if retained.len() < MAX_RETAINED_CELLS
                && let Some(left) = remaining.checked_sub(bytes)
            {
                remaining = left;
                // Cleanup timing is not timing for the later wait that retrieves this result.
                *duration = None;
                closed.push(format!("{cell_id} ({status})"));
                retained.insert(
                    cell_id,
                    RetainedCell {
                        response,
                        terminal_ids: terminals,
                    },
                );
            }
        }
        if let Some(error) = failure {
            return Err(error);
        }
        let unavailable = count - retained.len();
        *self.retained.lock().unwrap_or_else(PoisonError::into_inner) = retained;
        let mut warning = format!(
            "The native response ended with {count} uncollected Code Mode cell(s). No script will be resumed automatically."
        );
        if !closed.is_empty() {
            closed.sort_unstable();
            warning.push_str(&format!(
                " Terminal results available through wait while this native session and its context remain unchanged: {}.",
                closed.join(", ")
            ));
        }
        if unavailable > 0 {
            warning.push_str(&format!(
                " No result could be retained for {unavailable} cell(s)."
            ));
        }
        if !terminal_ids.is_empty() {
            warning.push_str(&format!(" Terminal session IDs observed during cleanup (current status unverified): {terminal_ids:?}. Check them before rerunning commands."));
        }
        Ok(Some(warning))
    }
}
