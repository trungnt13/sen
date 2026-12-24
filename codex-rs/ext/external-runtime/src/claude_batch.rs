use crate::process::ExternalProcess;
use crate::process::STOP_TIMEOUT;
use anyhow::Context;
use anyhow::Result;
use serde_json::Value;
use serde_json::json;
use tokio::sync::oneshot;
use tokio::time::Instant;
use tokio::time::timeout_at;

pub(super) const BATCH_HOOK: &str = "sen_post_tool_batch";
const BATCH_STATUS: &str =
    "[SEN runtime event, not human input or a new request] Tool batch complete.";

/// The next foreground step is paused at an eligible native tool-batch boundary.
pub struct ClaudeToolBatch {
    pub tool_count: usize,
    /// Return a level only when it needs to change; dropping the reply leaves it unchanged.
    pub reply: oneshot::Sender<Option<String>>,
    /// Resolves only after Claude confirms the setting and accepts the wake input.
    pub applied: oneshot::Receiver<()>,
}

pub(super) struct BatchHook {
    pub(super) id: String,
    pub(super) deadline: Instant,
    pub(super) stage: BatchStage,
    pub(super) applied: oneshot::Sender<()>,
}

pub(super) enum BatchStage {
    Decide(oneshot::Receiver<Option<String>>),
    Apply { id: String, effort: String },
    Confirm { id: String, effort: String },
    Queue(String),
}

pub(super) fn post_tool_batch(frame: &Value) -> Option<(&str, &Value)> {
    let request = &frame["request"];
    (frame["type"] == "control_request"
        && request["subtype"] == "hook_callback"
        && request["callback_id"] == BATCH_HOOK
        && request["input"]["hook_event_name"] == "PostToolBatch")
        .then_some((frame["request_id"].as_str()?, &request["input"]))
}

impl BatchHook {
    // All writes share the deadline for the paused native step.
    #[tracing::instrument(skip_all)]
    pub(super) async fn send(
        &mut self,
        process: &mut ExternalProcess,
        stage: BatchStage,
    ) -> Result<()> {
        let frame = match &stage {
            BatchStage::Apply { id, effort } => json!({
                "type":"control_request", "request_id":id,
                "request":{"subtype":"apply_flag_settings", "settings":{"effortLevel":effort}},
            }),
            BatchStage::Confirm { id, .. } => json!({
                "type":"control_request", "request_id":id, "request":{"subtype":"get_settings"},
            }),
            // A confirmed flag alone does not activate effort in a running native loop.
            BatchStage::Queue(id) => json!({
                "type":"user", "uuid":id, "message":{"role":"user", "content":BATCH_STATUS},
            }),
            BatchStage::Decide(_) => unreachable!("decisions are local"),
        };
        timeout_at(self.deadline, process.write_frame(frame))
            .await
            .context("Claude step update timed out")??;
        self.stage = stage;
        Ok(())
    }
}

#[tracing::instrument(skip_all)]
pub(super) async fn release_batch_hook(process: &mut ExternalProcess, id: &str) -> Result<()> {
    tokio::time::timeout(
        STOP_TIMEOUT,
        process.write_frame(json!({
            "type": "control_response",
            "response": {"subtype": "success", "request_id": id, "response": {}},
        })),
    )
    .await
    .context("releasing the Claude tool-batch hook timed out")?
}
