use super::*;
use crate::thread_input::InputWaitOutcome as WaitOutcome;
use crate::thread_input::subscribe_input_activity;
use crate::thread_input::wait_for_activity;
use crate::tools::context::ToolCallSource;
use crate::tools::handlers::multi_agents_spec::WaitAgentTimeoutOptions;
use crate::tools::handlers::multi_agents_spec::create_wait_agent_tool_v2;
use codex_tools::ToolSpec;
use std::collections::HashMap;
use std::sync::PoisonError;
use std::time::Duration;
use tokio::time::Instant;

/// Bounds for holding a wait that would report the same unread input again.
const MIN_REPEAT_DELAY: Duration = Duration::from_secs(1);
const MAX_REPEAT_DELAY: Duration = Duration::from_secs(30);

#[derive(Default)]
pub(crate) struct Handler {
    options: WaitAgentTimeoutOptions,
}

impl Handler {
    pub(crate) fn new(options: WaitAgentTimeoutOptions) -> Self {
        Self { options }
    }
}

impl ToolExecutor<ToolInvocation> for Handler {
    fn tool_name(&self) -> ToolName {
        ToolName::plain("wait_agent")
    }

    fn supports_parallel_tool_calls(&self) -> bool {
        true
    }

    fn spec(&self) -> ToolSpec {
        create_wait_agent_tool_v2(self.options)
    }

    fn handle(&self, invocation: ToolInvocation) -> codex_tools::ToolExecutorFuture<'_> {
        Box::pin(self.handle_call(invocation))
    }
}

impl Handler {
    async fn handle_call(
        &self,
        invocation: ToolInvocation,
    ) -> Result<Box<dyn crate::tools::context::ToolOutput>, FunctionCallError> {
        let ToolInvocation {
            session,
            step_context,
            payload,
            call_id,
            tool_name,
            ..
        } = invocation;
        let turn = step_context.turn.clone();
        let arguments = function_arguments(payload)?;
        let args: WaitArgs = parse_arguments(&arguments)?;
        let reason = codex_tools::WaitReason::new(&args.reason)
            .map_err(FunctionCallError::RespondToModel)?;
        let min_timeout_ms = turn.config.multi_agent_v2.min_wait_timeout_ms;
        let max_timeout_ms = turn.config.multi_agent_v2.max_wait_timeout_ms;
        let default_timeout_ms = turn.config.multi_agent_v2.default_wait_timeout_ms;
        let requested_timeout_ms = args.timeout_ms;
        let timeout_ms = match requested_timeout_ms {
            Some(ms) if ms > max_timeout_ms => {
                return Err(FunctionCallError::RespondToModel(format!(
                    "timeout_ms must be at most {max_timeout_ms}"
                )));
            }
            Some(ms) => ms.max(min_timeout_ms),
            None => default_timeout_ms,
        };

        let (mut activity_rx, mut pending_activity) =
            subscribe_input_activity(&session, &turn.sub_id).await;

        session
            .emit_turn_item_started(
                &turn,
                &TurnItem::CollabAgentToolCall(CollabAgentToolCallItem {
                    id: call_id.to_string(),
                    tool: CollabAgentTool::Wait,
                    status: CollabAgentToolCallStatus::InProgress,
                    sender_thread_id: session.thread_id,
                    receiver_thread_ids: Vec::new(),
                    receiver_agents: Vec::new(),
                    prompt: None,
                    model: None,
                    reasoning_effort: None,
                    agents_states: Default::default(),
                }),
            )
            .await;

        // Keep the Code Mode call open on implicit yields, as terminal waits do.
        let cell = match &invocation.source {
            ToolCallSource::CodeMode { cell_id, .. } => session
                .services
                .code_mode_service
                .cell_waits(cell_id.clone()),
            _ => None,
        };
        let (collector, reported) = cell
            .as_ref()
            .map(|waits| {
                let mut waits = waits.lock().unwrap_or_else(PoisonError::into_inner);
                (
                    waits.track_collector(/*process_id*/ None),
                    waits.reported_input.take(),
                )
            })
            .unzip();
        let mut repeat_delay = MIN_REPEAT_DELAY;
        let wait_started = Instant::now();
        let deadline = wait_started + Duration::from_millis(timeout_ms as u64);
        // Waiting does not consume pending input. Without this delay, a loop in one cell
        // would report the same input as fast as it can run.
        if pending_activity.is_some()
            && let Some((mut reported, delay)) = reported.flatten()
        {
            let until = deadline.min(Instant::now() + delay);
            let news = match tokio::time::timeout_at(until, reported.changed()).await {
                Ok(changed) => changed.ok().map(|()| *reported.borrow_and_update()),
                Err(_) => {
                    repeat_delay = (delay * 2).min(MAX_REPEAT_DELAY);
                    None
                }
            };
            // The old input may have been taken. Keep news even if it was taken too.
            if let Ok((activity, pending)) =
                tokio::time::timeout_at(deadline, subscribe_input_activity(&session, &turn.sub_id))
                    .await
            {
                (activity_rx, pending_activity) = (activity, pending);
            }
            pending_activity = pending_activity.max(news);
        }
        let outcome = tokio::time::timeout_at(
            deadline,
            wait_for_activity(&mut activity_rx, pending_activity),
        )
        .await
        .unwrap_or(WaitOutcome::TimedOut);
        drop(collector);
        if outcome != WaitOutcome::TimedOut
            && let Some(waits) = cell
        {
            waits
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .reported_input = Some((activity_rx, repeat_delay));
        }
        // A completed wait may wake for a message, user input, or its timeout.
        // Dropped waits do not have an observed outcome and are not included.
        turn.session_telemetry.record_duration(
            "codex.multi_agent.wait.duration_ms",
            wait_started.elapsed(),
            &[(
                "outcome",
                match outcome {
                    WaitOutcome::MailboxActivity => "mailbox",
                    WaitOutcome::Steered => "steered",
                    WaitOutcome::TimedOut => "timed_out",
                },
            )],
        );
        if outcome == WaitOutcome::MailboxActivity
            && let Some(mailbox) = turn
                .extension_data
                .get::<crate::external_runtime::NativeMailbox>()
        {
            mailbox.notify_wait();
        }
        let mut result = WaitAgentResult::from_outcome(outcome, requested_timeout_ms, timeout_ms);
        if result.timed_out {
            turn.record_system1_quiet_wait(&invocation.source);
        }
        let reminder = match outcome {
            WaitOutcome::Steered => codex_tools::WaitReminder::Interrupted,
            WaitOutcome::MailboxActivity | WaitOutcome::TimedOut => {
                codex_tools::WaitReminder::Returned
            }
        };
        let wait_tool = match tool_name.namespace.as_deref() {
            Some(namespace) => format!("{namespace}.{}", tool_name.name),
            None => tool_name.name,
        };
        result.message.push(' ');
        result
            .message
            .push_str(&reason.reminder(&wait_tool, reminder));

        session
            .emit_turn_item_completed(
                &turn,
                TurnItem::CollabAgentToolCall(CollabAgentToolCallItem {
                    id: call_id.into(),
                    tool: CollabAgentTool::Wait,
                    status: CollabAgentToolCallStatus::Completed,
                    sender_thread_id: session.thread_id,
                    receiver_thread_ids: Vec::new(),
                    receiver_agents: Vec::new(),
                    prompt: None,
                    model: None,
                    reasoning_effort: None,
                    agents_states: HashMap::new(),
                }),
            )
            .await;

        Ok(wait_agent_output(result))
    }
}

impl CoreToolRuntime for Handler {
    fn matches_kind(&self, payload: &ToolPayload) -> bool {
        matches!(payload, ToolPayload::Function { .. })
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WaitArgs {
    reason: String,
    timeout_ms: Option<i64>,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct WaitAgentResult {
    pub(crate) message: String,
    pub(crate) timed_out: bool,
}

impl WaitAgentResult {
    fn from_outcome(
        outcome: WaitOutcome,
        requested_timeout_ms: Option<i64>,
        timeout_ms: i64,
    ) -> Self {
        let message = match outcome {
            WaitOutcome::MailboxActivity => "Wait completed.",
            WaitOutcome::Steered => "Wait interrupted by new input.",
            WaitOutcome::TimedOut => "Wait timed out.",
        };
        let message = match requested_timeout_ms {
            Some(requested_timeout_ms) if requested_timeout_ms < timeout_ms => format!(
                "{message}\n\nRequested timeout of {requested_timeout_ms}ms was clamped to the minimum of {timeout_ms}ms."
            ),
            Some(_) | None => message.to_string(),
        };
        Self {
            message,
            timed_out: outcome == WaitOutcome::TimedOut,
        }
    }
}
