use super::DynamicToolOutput;
use crate::tools::context::ToolOutput;
use codex_protocol::ThreadId;
use codex_protocol::models::FunctionCallOutputContentItem::InputText;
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
    pub(super) fn pending_threads(&self, targets: &[Target]) -> Vec<ThreadId> {
        if targets.is_empty() || !self.success_for_logging() {
            return Vec::new();
        }
        let reply = match self {
            Self::ContentItems(output) => match output.body.as_slice() {
                [InputText { text }] => serde_json::from_str::<Reply>(text).ok(),
                _ => None,
            },
            Self::StructuredContent(result) => {
                Reply::deserialize(&result["structuredContent"]).ok()
            }
        };
        let Some(reply) = reply.filter(|r| !r.interrupted) else {
            return Vec::new();
        };
        let mut ids = Vec::new();
        for target in targets {
            let id = target.thread_id;
            let mut matches = reply.polls.iter().filter(|p| {
                p.thread.id == id
                    && (target.host_id.is_none() || target.host_id == p.thread.host_id)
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
}
