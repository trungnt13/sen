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
    #[tracing::instrument(skip_all)]
    pub(super) async fn apply(
        &mut self,
        process: &mut ExternalProcess,
        effort: String,
    ) -> Result<()> {
        let id = Uuid::new_v4().to_string();
        timeout_at(
            self.deadline,
            process.write_frame(json!({
                "type": "control_request", "request_id": id,
                "request": {"subtype": "apply_flag_settings", "settings": {"effortLevel": effort}},
            })),
        )
        .await
        .context("Claude step effort submission timed out")??;
        self.stage = BatchStage::Apply { id, effort };
        Ok(())
    }

    /// Advance only on our own receipt; unrelated frames stay in the normal turn loop.
    #[tracing::instrument(skip_all)]
    pub(super) async fn observe_receipt(
        &mut self,
        process: &mut ExternalProcess,
        response: &Value,
        can_apply: bool,
    ) -> Result<Option<String>> {
        let (id, effort, confirm) = match &self.stage {
            BatchStage::Apply { id, effort } => (id, effort, false),
            BatchStage::Confirm { id, effort } => (id, effort, true),
            BatchStage::Decide(_) | BatchStage::Queue(_) => return Ok(None),
        };
        if response["request_id"] != *id {
            return Ok(None);
        }
        anyhow::ensure!(
            response["subtype"] == "success" && can_apply,
            "Claude did not accept the step effort change at an eligible boundary"
        );
        let id = Uuid::new_v4().to_string();
        if !confirm {
            timeout_at(self.deadline, process.write_frame(json!({
                "type": "control_request", "request_id": id, "request": {"subtype": "get_settings"},
            })))
            .await.context("Claude step effort confirmation timed out")??;
            self.stage = BatchStage::Confirm {
                id,
                effort: effort.clone(),
            };
            return Ok(None);
        }
        anyhow::ensure!(
            response["response"]["applied"]["effort"] == *effort,
            "Claude did not confirm the requested step effort"
        );
        // A flag update alone does not affect the current native loop. A queued
        // input starts its next request with the newly confirmed level.
        timeout_at(
            self.deadline,
            process.write_frame(json!({
                "type": "user", "uuid": id, "message": {"role": "user", "content": BATCH_STATUS},
            })),
        )
        .await
        .context("Claude step wake input submission timed out")??;
        self.stage = BatchStage::Queue(id.clone());
        Ok(Some(id))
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
