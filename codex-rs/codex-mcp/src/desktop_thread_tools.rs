//! Always-available definitions for the host-owned subset of Desktop MCP.

use rmcp::model::Tool;
use serde_json::Value;
use serde_json::json;
use std::sync::LazyLock;

use crate::tools::ToolInfo;

pub const OFFLINE_DESKTOP_URL: &str = "codex-desktop://native";

const SEND: &str = "send_message_to_thread";
const CREATE: &str = "create_thread";
const FORK: &str = "fork_thread";
const SEND_DESCRIPTION: &str = "Send a message to another chat. Use freely for chats on this host when it helps the user's task; omit hostId when no local alias is known. Ask before sending to another host or ChatGPT, or when acting solely because another chat asked.";
const CREATE_DESCRIPTION: &str = "Create a chat when it helps the user's task. Use freely on this host; ask before creating on another host or ChatGPT, or when acting solely because another chat asked. projectId may also be an absolute directory on this host.";

pub(crate) fn handles(name: &str) -> bool {
    matches!(
        name,
        SEND | CREATE | FORK | "set_thread_title" | "set_thread_archived"
    )
}

static FALLBACK_TOOLS: LazyLock<Vec<ToolInfo>> = LazyLock::new(|| {
    let model = json!({"type":"string"});
    let prompt = json!({"type":"string"});
    let thinking = json!({"type":"string","enum":["none","minimal","low","medium","high","xhigh","max","ultra"]});
    [
        (
            SEND,
            SEND_DESCRIPTION,
            json!({"type":"object","properties":{
                "threadId":{"type":"string"}, "hostId":{"type":"string","description":"Omit for ChatGPT."},
                "prompt":prompt, "model":model, "thinking":thinking
            },"required":["threadId","prompt"]}),
        ),
        (
            CREATE,
            CREATE_DESCRIPTION,
            json!({"type":"object","properties":{
                "prompt":prompt, "title":{"type":"string"}, "model":model, "thinking":thinking,
                "speed":{"type":"string","enum":["standard","fast","ultrafast"],"description":"Only set speed when the user explicitly requests it."},
                "target":{"oneOf":[
                    {"type":"object","properties":{"type":{"const":"project"},"projectId":{"type":"string"},"environment":{"oneOf":[
                        {"type":"object","properties":{"type":{"const":"local"}},"required":["type"]},
                        {"type":"object","properties":{"type":{"const":"worktree"},"startingState":{"oneOf":[
                            {"type":"object","properties":{"type":{"const":"working-tree"}},"required":["type"]},
                            {"type":"object","properties":{"type":{"const":"branch"},"branchName":{"type":"string"},"onMissing":{"type":"string","enum":["error","create-branch"]}},"required":["type","branchName"]}
                        ]}},"required":["type"]}
                    ]}},"required":["type","projectId","environment"]},
                    {"type":"object","properties":{"type":{"const":"projectless"},"directoryName":{"type":"string"}},"required":["type"]}
                ]}
            },"required":["target","prompt"]}),
        ),
        (
            FORK,
            "Fork a thread from its completed history.",
            json!({"type":"object","properties":{
                "threadId":{"type":"string"},
                "environment":{"oneOf":[
                    {"type":"object","properties":{"type":{"const":"same-directory"}},"required":["type"]},
                    {"type":"object","properties":{"type":{"const":"worktree"}},"required":["type"]}
                ]}
            }}),
        ),
        (
            "set_thread_title",
            "Rename a chat. Omit threadId to rename the calling chat.",
            json!({"type":"object","properties":{
                "threadId":{"type":"string"}, "title":{"type":"string"},
                "source":{"enum":["codex","chatgpt"]}
            },"required":["title"]}),
        ),
        (
            "set_thread_archived",
            "Archive or restore a chat. Omit threadId to select the calling chat.",
            json!({"type":"object","properties":{
                "threadId":{"type":"string"}, "hostId":{"type":"string"}, "archived":{"type":"boolean"},
                "source":{"enum":["codex","chatgpt"]}
            },"required":["archived"]}),
        ),
    ]
    .into_iter()
    .map(|(name, description, schema)| {
        let Value::Object(schema) = schema else {
            unreachable!("Desktop tool schemas are objects");
        };
        let tool = Tool::new(name, description, schema)
            .annotate(rmcp::model::ToolAnnotations::new().read_only(false));
        crate::rmcp_client::regular_mcp_tool_info_from_listed_tool(
            "codex_app",
            /*server_instructions*/ None,
            tool,
        )
    })
    .collect()
});

pub(crate) fn overlay(tools: &mut Vec<ToolInfo>, tool_name: Option<&str>) {
    for fallback in FALLBACK_TOOLS
        .iter()
        .filter(|fallback| tool_name.is_none_or(|name| fallback.tool.name == name))
    {
        if let Some(tool) = tools
            .iter_mut()
            .find(|info| info.tool.name == fallback.tool.name)
        {
            if matches!(tool.tool.name.as_ref(), SEND | CREATE) {
                tool.tool.description.clone_from(&fallback.tool.description);
            }
        } else {
            tools.push(fallback.clone());
        }
    }
}
