use crate::process::ExternalProcess;
use crate::process::STOP_TIMEOUT;
use anyhow::Context;
use anyhow::Result;
use serde_json::Value;
use serde_json::json;
use tokio::sync::oneshot;
use tokio::time::Instant;
use tokio::time::timeout_at;
use uuid::Uuid;

pub(super) const BATCH_HOOK: &str = "sen_post_tool_batch";
const BATCH_STATUS: &str =
    "[SEN runtime event, not human input or a new request] Tool batch complete.";

/// A pause after a foreground tool batch, before the next native model request.
pub struct ClaudeToolBatch {
    pub tool_count: usize,
    pub(super) can_change_effort: bool,
    pub(super) can_stop_for_context_reset: bool,
    pub(super) reply: oneshot::Sender<BatchDecision>,
    pub(super) applied: oneshot::Receiver<()>,
}

impl ClaudeToolBatch {
    pub fn can_change_effort(&self) -> bool {
        self.can_change_effort
    }

    /// False while there are native background tasks or unconsumed steering inputs.
    pub fn can_stop_for_context_reset(&self) -> bool {
        self.can_stop_for_context_reset
    }

    pub fn continue_turn(self) {
        let _ = self.reply.send(BatchDecision::Continue);
    }

    /// Request a normal hook stop. The caller still needs a matched result and native idle.
    pub fn stop_for_context_reset(self) {
        let _ = self.reply.send(BatchDecision::StopForContextReset);
    }

    /// Wait for both the confirmed setting and the accepted wake input.
    #[tracing::instrument(skip_all)]
    pub async fn change_effort(self, effort: String) -> bool {
        self.reply.send(BatchDecision::ChangeEffort(effort)).is_ok() && self.applied.await.is_ok()
    }
}

pub(super) enum BatchDecision {
    Continue,
    ChangeEffort(String),
    StopForContextReset,
}

pub(super) struct BatchHook {
    pub(super) id: String,
    pub(super) deadline: Instant,
    pub(super) stage: BatchStage,
    pub(super) applied: oneshot::Sender<()>,
}

pub(super) enum BatchStage {
    Decide(oneshot::Receiver<BatchDecision>),
    Change(EffortChange),
    Queue(String),
}

pub(super) fn post_tool_batch(frame: &Value) -> Option<(&str, &Value)> {
    let request = frame.get("request")?;
    if frame["type"] == "control_request"
        && request["subtype"] == "hook_callback"
        && request["callback_id"] == BATCH_HOOK
        && request["input"]["hook_event_name"] == "PostToolBatch"
    {
        return Some((frame["request_id"].as_str()?, &request["input"]));
    }
    None
}

/// Idle and mid-turn changes use the same two correlated receipts.
pub(super) struct EffortChange {
    pub(super) id: String,
    effort: Option<String>,
    confirming: bool,
}

impl EffortChange {
    pub(super) fn new(effort: Option<String>) -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            effort,
            confirming: false,
        }
    }

    pub(super) fn request(&self) -> Value {
        let request = if self.confirming {
            json!({"subtype":"get_settings"})
        } else {
            json!({"subtype":"apply_flag_settings", "settings":{"effortLevel":self.effort}})
        };
        json!({"type":"control_request", "request_id":self.id, "request":request})
    }

    /// The first receipt only accepts the write. Read back the applied setting.
    pub(super) fn confirmed(&mut self, receipt: &Value) -> Result<bool> {
        anyhow::ensure!(
            receipt["subtype"] == "success",
            "Claude rejected the effort change"
        );
        if !self.confirming {
            self.confirming = true;
            self.id = Uuid::new_v4().to_string();
            return Ok(false);
        }
        if let Some(effort) = &self.effort {
            anyhow::ensure!(
                receipt["response"]["applied"]["effort"] == *effort,
                "Claude did not confirm requested effort `{effort}`"
            );
        }
        Ok(true)
    }
}

impl BatchHook {
    #[tracing::instrument(skip_all)]
    pub(super) async fn send(&self, process: &mut ExternalProcess) -> Result<()> {
        let frame = match &self.stage {
            BatchStage::Change(change) => change.request(),
            // A confirmed flag alone does not activate effort in a running native loop.
            BatchStage::Queue(id) => json!({
                "type":"user", "uuid":id, "message":{"role":"user", "content":BATCH_STATUS},
            }),
            BatchStage::Decide(_) => unreachable!("decisions are local"),
        };
        timeout_at(self.deadline, process.write_frame(frame))
            .await
            .context("Claude step update timed out")?
    }
}

#[tracing::instrument(skip_all)]
pub(super) async fn release_batch_hook(process: &mut ExternalProcess, id: &str) -> Result<()> {
    reply_to_batch_hook(process, id, json!({})).await
}

/// End the foreground agentic loop without a second inference request on the old window.
#[tracing::instrument(skip_all)]
pub(super) async fn stop_at_batch_hook(process: &mut ExternalProcess, id: &str) -> Result<()> {
    reply_to_batch_hook(
        process,
        id,
        json!({"continue": false, "stopReason": "SEN is starting a fresh context window."}),
    )
    .await
}

#[tracing::instrument(skip_all)]
async fn reply_to_batch_hook(process: &mut ExternalProcess, id: &str, output: Value) -> Result<()> {
    tokio::time::timeout(
        STOP_TIMEOUT,
        process.write_frame(json!({
            "type": "control_response",
            "response": {"subtype": "success", "request_id": id, "response": output},
        })),
    )
    .await
    .context("releasing the Claude tool-batch hook timed out")?
}
