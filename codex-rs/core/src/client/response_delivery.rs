//! Settles completed responses and releases output according to the configured processing mode.

use crate::client_common::ChargePosting;
use crate::client_common::ResponseEvent;
use crate::client_common::SamplingEvent;
use crate::client_common::SamplingOutput;
use crate::client_common::sampling_output;
use codex_api::ApiError;
use codex_protocol::error::CodexErrorDetails;
use codex_protocol::error::Result;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use tokio::sync::mpsc;

const MAX_BUFFERED_EVENTS: usize = 65_535;

#[derive(Default)]
pub(super) struct ResponseDelivery {
    held: Vec<ResponseEvent>,
    wait_for_output: bool,
    pub(super) settlement_started: Arc<AtomicBool>,
    settlement: Option<(
        Arc<crate::session::session::Session>,
        Arc<crate::session::turn_context::TurnContext>,
    )>,
}

impl ResponseDelivery {
    pub(super) fn new(
        settlement: Option<(
            Arc<crate::session::session::Session>,
            Arc<crate::session::turn_context::TurnContext>,
        )>,
        wait_for_output: bool,
    ) -> Self {
        Self {
            held: Vec::new(),
            wait_for_output,
            settlement_started: Default::default(),
            settlement,
        }
    }

    pub(super) fn would_overflow(
        &self,
        event: &std::result::Result<ResponseEvent, ApiError>,
    ) -> bool {
        self.held.len() >= MAX_BUFFERED_EVENTS && event.as_ref().is_ok_and(|item| self.holds(item))
    }

    fn holds(&self, item: &ResponseEvent) -> bool {
        if self.wait_for_output && matches!(sampling_output(item), SamplingOutput::Provisional) {
            return true;
        }
        !matches!(
            item,
            ResponseEvent::Completed { .. } | ResponseEvent::SafetyBuffering(_)
        ) && self.settlement.as_ref().is_some_and(|(_, turn)| {
            turn.config.response_process_mode
                == codex_config::config_toml::ResponseProcessMode::AfterCompleteResponse
        })
    }

    /// Return false when the turn has stopped receiving this attempt's output.
    pub(super) async fn send_or_hold(
        &mut self,
        event: Result<ResponseEvent>,
        tx: &mpsc::Sender<SamplingEvent>,
    ) -> bool {
        let terminal = match event {
            Ok(ResponseEvent::Completed { .. }) | Err(_) => event.into(),
            Ok(item) if self.holds(&item) => {
                self.held.push(item);
                return true;
            }
            Ok(item) => {
                if self.wait_for_output
                    && matches!(sampling_output(&item), SamplingOutput::Accepted)
                {
                    self.wait_for_output = false;
                    if !self.release_held(tx).await {
                        return false;
                    }
                }
                return tx.send(Ok(item).into()).await.is_ok();
            }
        };
        let released = self.release(terminal, tx).await;
        match released {
            Ok(delivered) => delivered,
            Err(error) => tx.send(Err(error).into()).await.is_ok(),
        }
    }

    async fn release(
        &mut self,
        mut terminal: SamplingEvent,
        tx: &mpsc::Sender<SamplingEvent>,
    ) -> Result<bool> {
        if let Some((session, turn)) = &self.settlement
            && let Ok(ResponseEvent::Completed { token_usage, .. }) = &terminal.event
        {
            self.settlement_started.store(true, Ordering::Release);
            let usage = crate::client_common::SamplingUsage {
                provider: token_usage.clone(),
                posting: ChargePosting::Unposted,
            };
            terminal.posting = match session
                .record_rollout_budget_usage(&turn.sub_id, &usage)
                .await
            {
                Ok(()) => ChargePosting::Posted,
                Err(error)
                    if matches!(error.details(), CodexErrorDetails::SessionBudgetExceeded) =>
                {
                    ChargePosting::PostedTurnExhausted
                }
                Err(error) => return Err(error),
            };
        }
        if terminal.event.is_ok() && !self.release_held(tx).await {
            return Ok(false);
        }
        Ok(tx.send(terminal).await.is_ok())
    }

    async fn release_held(&mut self, tx: &mpsc::Sender<SamplingEvent>) -> bool {
        for item in std::mem::take(&mut self.held) {
            if tx.send(Ok(item).into()).await.is_err() {
                return false;
            }
        }
        true
    }
}
