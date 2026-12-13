use std::future::Future;

use crate::function_tool::FunctionCallError;
use crate::session::turn_context::TurnContext;
use crate::tools::context::ToolCallSource;
use codex_tools::WaitReason;
use codex_tools::WaitReminder;
use serde_json::Value;
use serde_json::json;
use tokio_util::sync::CancellationToken;

pub(super) fn reason(arguments: &Value) -> Result<WaitReason, FunctionCallError> {
    let reason = arguments
        .get("reason")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            FunctionCallError::RespondToModel("wait_threads requires a reason string".to_string())
        })?;
    WaitReason::new(reason).map_err(FunctionCallError::RespondToModel)
}

pub(super) fn record_result(turn: &TurnContext, source: &ToolCallSource, value: &Value) {
    if value.get("errors").is_some() {
        turn.reset_system1_stability();
    } else if value["timedOut"] == true
        && value.get("wake") == Some(&Value::Null)
        && value.get("interrupted").is_none()
        && value["polls"].as_array().is_some_and(|polls| {
            !polls.is_empty() && polls.iter().all(|poll| poll["changed"] == false)
        })
    {
        turn.record_system1_quiet_wait(source);
    }
}

pub(super) fn interrupted(reason: &WaitReason, wait_tool: &str) -> Value {
    json!({
        "timedOut": false, "wake": null, "polls": [], "interrupted": true,
        "message": reason.reminder(wait_tool, WaitReminder::Interrupted),
    })
}

#[tracing::instrument(skip_all)]
pub(super) async fn observe<T>(
    observation: impl Future<Output = T>,
    preempt: Option<&CancellationToken>,
    cancellation: &CancellationToken,
) -> Option<T> {
    tokio::pin!(observation);
    let Some(preempt) = preempt else {
        return Some(observation.await);
    };
    tokio::select! {
        biased;
        result = &mut observation => Some(result),
        _ = preempt.cancelled() => {
            cancellation.cancel();
            observation.await;
            None
        }
    }
}
