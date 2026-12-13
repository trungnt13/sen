use super::DynamicToolOutput;
use crate::tools::context::ToolOutput;
use codex_protocol::ThreadId;
use codex_protocol::models::FunctionCallOutputContentItem;
use serde::Deserialize;
use serde_json::Value;

// Read only status metadata. Desktop can include large messages and tool output.
#[derive(Deserialize)]
struct Reply {
    polls: Vec<Poll>,
    #[serde(default)]
    errors: Vec<PollError>,
    #[serde(default)]
    interrupted: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PollError {
    thread_id: ThreadId,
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

pub(super) fn targets(args: &Value) -> Vec<(ThreadId, Option<String>)> {
    let Some(items) = args["targets"].as_array() else {
        return Vec::new();
    };
    items
        .iter()
        .take(8)
        .filter_map(|target| {
            let id = ThreadId::from_string(target["threadId"].as_str()?).ok()?;
            Some((id, target["hostId"].as_str().map(str::to_owned)))
        })
        .collect()
}

impl DynamicToolOutput {
    pub(super) fn pending_threads(&self, targets: &[(ThreadId, Option<String>)]) -> Vec<ThreadId> {
        if targets.is_empty() || !self.success_for_logging() {
            return Vec::new();
        }
        let reply = match self {
            Self::ContentItems(output) => match output.body.as_slice() {
                [FunctionCallOutputContentItem::InputText { text }] => {
                    serde_json::from_str::<Reply>(text)
                }
                _ => return Vec::new(),
            },
            Self::StructuredContent(result) => Reply::deserialize(&result["structuredContent"]),
        };
        let Ok(reply) = reply else { return Vec::new() };
        targets
            .iter()
            .filter_map(|(id, host)| {
                if reply.interrupted || reply.errors.iter().any(|error| error.thread_id == *id) {
                    return None;
                }
                let mut matching = reply.polls.iter().filter(|poll| {
                    poll.thread.id == *id
                        && host
                            .as_ref()
                            .is_none_or(|h| poll.thread.host_id.as_ref() == Some(h))
                });
                let poll = matching.next()?;
                (matching.next().is_none()
                    && poll.thread.status["type"] == "active"
                    && poll.thread.status["activeFlags"]
                        .as_array()
                        .is_some_and(Vec::is_empty)
                    && poll.latest_turn.as_ref()?.status == "inProgress")
                    .then_some(*id)
            })
            .collect()
    }

    // Decorate only the model-facing reply, not the completed client item.
    pub(super) fn add_wait_reminder(&mut self, reminder: String) {
        let decorate = |value: &mut Value| {
            let fields = value.as_object_mut()?;
            fields.entry("message").or_insert(Value::String(reminder));
            Some(value.to_string())
        };
        match self {
            Self::ContentItems(output) => {
                if let [FunctionCallOutputContentItem::InputText { text }] =
                    output.body.as_mut_slice()
                    && let Ok(mut value) = serde_json::from_str(text)
                    && let Some(updated) = decorate(&mut value)
                {
                    *text = updated;
                }
            }
            Self::StructuredContent(result) => {
                if let Some(updated) = result.get_mut("structuredContent").and_then(decorate) {
                    result["content"][0]["text"] = Value::String(updated);
                }
            }
        }
    }
}
