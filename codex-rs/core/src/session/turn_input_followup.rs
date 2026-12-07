//! Admits a board follow-up as an explicit idle start without enqueuing it as mail.

use crate::agent::helper_daybreak::turn::HelperTurnAdmission;
use crate::session::TurnInput;
use crate::session::session::Session;
use crate::state::ActiveTurn;
use crate::tasks::RegularTask;
use codex_protocol::error::Result as CodexResult;
use codex_protocol::protocol::InterAgentCommunication;
use codex_protocol::turn_input::NotSubmittedReason;
use codex_protocol::turn_input::StartIfIdleSubmission;
use codex_protocol::turn_input::TurnInputSubmission;
use codex_protocol::turn_input::TurnStartOptions;
use std::sync::Arc;

impl Session {
    /// Attempts an explicit follow-up without leaving input for a later turn on refusal.
    #[tracing::instrument(skip_all)]
    #[expect(
        clippy::await_holding_invalid_type,
        reason = "idle and pending trigger checks must precede reservation under the same lock"
    )]
    pub(crate) async fn start_followup_if_idle(
        self: &Arc<Self>,
        communication: InterAgentCommunication,
        start_options: TurnStartOptions,
    ) -> CodexResult<StartIfIdleSubmission> {
        self.conversation.check_history_recovery()?;
        let (turn_state, _admission) = {
            let mut active = self.active_turn.lock().await;
            if self.turn_starts_closed() {
                return Ok(StartIfIdleSubmission::NotSubmitted {
                    reason: NotSubmittedReason::ServerDraining,
                });
            }
            if active.is_some() || self.has_outstanding_durable_sleep() {
                return Ok(StartIfIdleSubmission::NotSubmitted {
                    reason: NotSubmittedReason::NotIdle,
                });
            }
            if self.input_queue.has_trigger_turn_mailbox_items().await {
                return Ok(StartIfIdleSubmission::NotSubmitted {
                    reason: NotSubmittedReason::PendingTriggerTurn,
                });
            }
            let Some(admission) = self.services.extensions.admit_turn_start() else {
                return Ok(StartIfIdleSubmission::NotSubmitted {
                    reason: NotSubmittedReason::ServerDraining,
                });
            };
            self.check_rollout_budget()?;
            if self.host_turn_admission().is_none() {
                let state = self.state.lock().await;
                let configuration = &state.session_configuration;
                let version = self.multi_agent_version().unwrap_or_else(|| {
                    configuration
                        .original_config_do_not_use
                        .multi_agent_version_from_features()
                });
                self.services
                    .agent_control
                    .check_turn_admission(version, &configuration.session_source)?;
            }
            let turn = active.insert(ActiveTurn::default());
            (Arc::clone(&turn.turn_state), admission)
        };

        let helper_admission = HelperTurnAdmission::capture(self);
        let Some(configuration) = self
            .pending_work_turn_configuration(&turn_state, /*explicit_followup*/ true)
            .await?
        else {
            return Ok(StartIfIdleSubmission::NotSubmitted {
                reason: NotSubmittedReason::Superseded,
            });
        };
        let sub_id = uuid::Uuid::new_v4().to_string();
        let turn_context = self
            .new_pending_work_turn_context(
                sub_id.clone(),
                configuration,
                start_options,
                helper_admission,
            )
            .await;
        // The reference is initial task input, never a mailbox wake or steer.
        match Box::pin(self.start_task_with_reservation(
            turn_context,
            vec![TurnInput::InterAgentCommunication(communication.into())],
            RegularTask::new(),
            Some(Arc::clone(&turn_state)),
        ))
        .await
        {
            TurnInputSubmission::Started {
                turn_id,
                root_turn_id,
            } => Ok(StartIfIdleSubmission::Started {
                turn_id,
                root_turn_id,
            }),
            TurnInputSubmission::NotSubmitted { reason } => {
                let mut active = self.active_turn.lock().await;
                if active.as_ref().is_some_and(|turn| {
                    Arc::ptr_eq(&turn.turn_state, &turn_state)
                        && turn.task.is_none()
                        && turn.finishing.is_none()
                        && turn.turn_id.as_ref().is_none_or(|id| id == &sub_id)
                }) {
                    *active = None;
                    self.external_runtime.turn_finished.notify_waiters();
                }
                Ok(StartIfIdleSubmission::NotSubmitted { reason })
            }
            TurnInputSubmission::Steered { .. } | TurnInputSubmission::Accepted => {
                unreachable!("a reserved task start cannot steer or enqueue input")
            }
        }
    }
}
