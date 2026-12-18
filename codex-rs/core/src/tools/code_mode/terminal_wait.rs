use std::time::Duration;
use std::time::Instant;

use codex_code_mode::RuntimeResponse;
use codex_code_mode::WaitOutcome;
use codex_code_mode::WaitRequest;
use futures::future::join_all;
use tokio_util::sync::CancellationToken;

use super::CodeModeService;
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
    pub(super) async fn observe_terminal_wait(
        &self,
        mut outcome: WaitOutcome,
        requested_ms: Option<u64>,
        max_output_tokens: Option<usize>,
        step: &StepContext,
        started: Instant,
    ) -> WaitOutcome {
        let Some(cell_id) = timer_yield(&outcome) else {
            return outcome;
        };
        if requested_ms.is_some() || super::is_agy(&step.settings.model_info) {
            return outcome;
        }

        // Snapshot only waits outstanding at this boundary. Subsequent JS
        // cannot keep extending the same observation indefinitely.
        let waits = self.terminal_waits(cell_id);
        let Some(deadline) = waits.iter().map(|(deadline, _)| *deadline).max() else {
            return outcome;
        };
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
            join_all(waits.iter().map(|(_, done)| done.cancelled())).await;
            tokio::time::sleep(Duration::from_secs(1)).await;
        };
        tokio::pin!(finished);
        while let Some(cell_id) = timer_yield(&outcome)
            && !signal.is_cancelled()
            && waits.iter().any(|(_, done)| !done.is_cancelled())
        {
            // Elicitation can pause the collector past its original deadline.
            // Its lifetime, not a second fixed timer, determines completion.
            let remaining = deadline
                .checked_duration_since(tokio::time::Instant::now())
                .unwrap_or(Duration::from_secs(30));
            let pending = self.wait(
                WaitRequest {
                    continue_observation: true,
                    cell_id: cell_id.clone(),
                    yield_time_ms: u64::try_from(remaining.as_millis())
                        .unwrap_or(u64::MAX)
                        .saturating_add(1_000),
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
