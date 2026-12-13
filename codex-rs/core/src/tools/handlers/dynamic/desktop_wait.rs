use super::DynamicToolOutput;
use crate::tools::context::ToolOutput;
use codex_protocol::ThreadId;
use codex_protocol::models::FunctionCallOutputContentItem;
use codex_tools::WaitReason;
use codex_tools::WaitReminder;
use serde::Deserialize;
use serde_json::Value;
use serde_json::json;

// Read only status metadata. Desktop can include large messages and tool output.
#[derive(Deserialize)]
struct Reply {
    polls: Vec<Poll>,
    #[serde(default)]
    errors: Vec<Target>,
    #[serde(default)]
    interrupted: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Target {
    pub(super) thread_id: ThreadId,
    host_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Poll {
    thread: Thread,
    latest_turn: Option<Turn>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Thread {
    id: ThreadId,
    host_id: Option<String>,
    status: Value,
}

#[derive(Deserialize)]
struct Turn {
    status: String,
}

impl DynamicToolOutput {
    // Skip messages and tool output in nested calls. Only direct text replies
    // need a mutable JSON object to carry the reminder.
    pub(super) fn desktop_wait(
        &mut self,
        targets: &[Target],
        direct: Option<&WaitReason>,
    ) -> Vec<ThreadId> {
        if !self.success_for_logging() {
            return Vec::new();
        }
        let mut parsed: Value;
        let value = match self {
            Self::ContentItems(output) => {
                let [FunctionCallOutputContentItem::InputText { text }] = output.body.as_slice()
                else {
                    return Vec::new();
                };
                if direct.is_none() {
                    return pending(targets, serde_json::from_str(text).ok());
                }
                parsed = serde_json::from_str(text).unwrap_or_default();
                &mut parsed
            }
            Self::StructuredContent(result) => &mut result["structuredContent"],
        };
        let ids = pending(targets, Reply::deserialize(&*value).ok());
        if let Some(reason) = direct
            && let Some(fields) = value.as_object_mut()
        {
            let mut message = reason.reminder("codex_app.wait_threads", WaitReminder::Returned);
            if !ids.is_empty() {
                let ids = json!(ids);
                message.push_str(&format!("\nPending thread IDs at last poll: {ids}"));
            }
            fields.entry("message").or_insert(Value::String(message));
            let text = value.to_string();
            match self {
                Self::ContentItems(output) => {
                    output.body[0] = FunctionCallOutputContentItem::InputText { text }
                }
                Self::StructuredContent(result) => {
                    result["content"][0]["text"] = Value::String(text)
                }
            }
        }
        ids
    }
}

fn pending(targets: &[Target], reply: Option<Reply>) -> Vec<ThreadId> {
    let Some(reply) = reply.filter(|r| !r.interrupted) else {
        return Vec::new();
    };
    let mut ids = Vec::new();
    for target in targets {
        let id = target.thread_id;
        let mut matches = reply.polls.iter().filter(|p| {
            p.thread.id == id && (target.host_id.is_none() || target.host_id == p.thread.host_id)
        });
        if let Some(poll) = matches.next()
            && matches.next().is_none()
            && poll.thread.status["type"] == "active"
            && poll.thread.status["activeFlags"] == json!([])
            && let Some(turn) = &poll.latest_turn
            && turn.status == "inProgress"
            && !reply.errors.iter().any(|e| e.thread_id == id)
        {
            ids.push(id);
        }
    }
    ids
}
