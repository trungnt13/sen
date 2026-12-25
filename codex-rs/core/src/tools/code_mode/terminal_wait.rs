use std::sync::Mutex;
use std::sync::PoisonError;
use std::time::Duration;
use std::time::Instant;

use codex_code_mode::RuntimeResponse;
use codex_code_mode::WaitOutcome;
use codex_code_mode::WaitRequest;
use futures::future::join_all;
use tokio_util::sync::CancellationToken;

use super::CodeModeService;
use super::output::CellWaits;
use crate::session::step_context::StepContext;

fn timer_yield(outcome: &WaitOutcome) -> Option<&codex_code_mode::CellId> {
    match outcome {
        WaitOutcome::LiveCell(RuntimeResponse::Yielded {
            timer_elapsed: true,
            cell_id,
            content_items,
            ..
        }) if content_items.is_empty() => Some(cell_id),
        _ => None,
    }
}

impl CodeModeService {
    // Keep the original tool future pending. Collect the same cell, never
    // restart the command or stdin poll. Older hosts don't report timer yields.
    #[tracing::instrument(level = "trace", skip_all)]
    pub(super) async fn observe_terminal_wait(
        &self,
        mut outcome: WaitOutcome,
        waits: &Mutex<CellWaits>,
        requested_ms: Option<u64>,
        max_output_tokens: Option<usize>,
        step: &StepContext,
        started: Instant,
    ) -> WaitOutcome {
        if requested_ms.is_some() || timer_yield(&outcome).is_none() {
            return outcome;
        }

        // Snapshot only the current collectors. Later calls in this cell
        // must not keep this observation alive.
        let waits = waits
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .collectors
            .iter()
            .map(|(done, _)| done.clone())
            .collect::<Vec<_>>();
        if waits.iter().all(CancellationToken::is_cancelled) {
            return outcome;
        }
        let signal = step
            .preempt
            .as_ref()
            .map(CancellationToken::child_token)
            .unwrap_or_default();
        let mut elapsed = outcome
            .code_mode_host_duration()
            .unwrap_or_else(|| started.elapsed());
        // On early exit allow JS to deliver the result, but don't lend the
        // rest of a long terminal timeout to unrelated work.
        let finished = async {
            join_all(waits.iter().map(CancellationToken::cancelled)).await;
            tokio::time::sleep(Duration::from_secs(1)).await;
        };
        tokio::pin!(finished);
        let agy = super::is_agy(&step.settings.model_info);
        while let Some(cell_id) = timer_yield(&outcome)
            && !signal.is_cancelled()
        {
            // The collector owns its deadline, including pauses. Use the
            // standard cadence internally, even for a very short initial yield.
            let mut yield_time_ms = codex_code_mode::DEFAULT_EXEC_YIELD_TIME_MS;
            if agy {
                // All observations, including the first one, share one MCP deadline.
                let remaining = super::AGY_MAX_OBSERVATION_MS
                    .saturating_sub(started.elapsed().as_millis() as u64);
                if remaining == 0 {
                    break;
                }
                yield_time_ms = yield_time_ms.min(remaining);
            }
            let pending = self.wait(
                WaitRequest {
                    cell_id: cell_id.clone(),
                    yield_time_ms,
                    max_output_tokens,
                },
                Some(signal.clone()),
            );
            tokio::pin!(pending);
            let result = tokio::select! {
                result = &mut pending => result,
                () = &mut finished => {
                    signal.cancel();
                    pending.await
                }
            };
            // A failed optional observation must not lose the usable cell
            // ID or close the initial dispatch gate before handoff.
            let Ok(result) = result else {
                break;
            };
            elapsed = result
                .code_mode_host_duration()
                .map_or_else(|| started.elapsed(), |extra| elapsed.saturating_add(extra));
            outcome = result.with_code_mode_host_duration(elapsed);
        }
        outcome
    }
}
