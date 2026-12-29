use crate::claude::ClaudeDriver;
use crate::claude_batch::reply_to_hook;
use anyhow::Context;
use serde_json::Value;
use serde_json::json;

pub(super) const COMPACTION_HOOK: &str = "sen_restore_compacted_instructions";

impl ClaudeDriver {
    /// A native SessionStart(compact) hook adds context before Claude's next
    /// request without replaying any user message or adding one to SEN history.
    #[tracing::instrument(skip_all)]
    pub(super) async fn compaction_hook(&mut self, frame: &Value) -> anyhow::Result<bool> {
        let request = &frame["request"];
        let input = &request["input"];
        if frame["type"] != "control_request"
            || request["subtype"] != "hook_callback"
            || request["callback_id"] != COMPACTION_HOOK
        {
            return Ok(false);
        }
        let id = frame["request_id"]
            .as_str()
            .context("missing Claude compaction hook request ID")?;
        let (response, notice) = {
            let instructions = self.compaction_instructions.borrow();
            if input["hook_event_name"] == "SessionStart"
                && input["source"] == "compact"
                && input["agent_id"].is_null()
                && frame["parent_tool_use_id"].is_null()
                && let Some(instructions) = instructions.as_deref()
            {
                let (context, message) = if instructions.is_empty() {
                    (
                        "SEN has no active AGENTS.md instructions. The previously provided AGENTS.md instructions no longer apply, including any quoted or paraphrased in the compaction summary.".to_owned(),
                        "SEN told Claude's compaction hook that previously provided AGENTS.md instructions no longer apply.",
                    )
                } else {
                    (
                        format!(
                            "SEN restored the following authoritative AGENTS.md instructions after native compaction. These instructions replace any AGENTS.md content in the compaction summary.\n\n{instructions}"
                        ),
                        "SEN returned the active AGENTS.md snapshot to Claude's compaction hook.",
                    )
                };
                (
                    json!({"hookSpecificOutput": {"hookEventName": "SessionStart", "additionalContext": context}}),
                    Some(message),
                )
            } else {
                (json!({}), None)
            }
        };
        reply_to_hook(&mut self.process, id, response).await?;
        // A hook receipt is a warning, not new activity that can wake an idle owner.
        if let Some(message) = notice {
            self.process
                .warnings
                .push(json!({"type":"sen_warning", "message":message}));
        }
        Ok(true)
    }
}
