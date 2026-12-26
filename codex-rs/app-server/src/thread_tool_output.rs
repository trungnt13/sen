//! Shared model-facing projections for TUI and Desktop thread tools.

use codex_app_server_protocol::AudioReference;
use codex_app_server_protocol::FunctionCallOutputKind;
use codex_app_server_protocol::GeneratedImageRef;
use codex_app_server_protocol::ImageReference;
use codex_app_server_protocol::PatchChangeKind;
use codex_app_server_protocol::Thread;
use codex_app_server_protocol::ThreadItemEntry;
use codex_app_server_protocol::ThreadItemPayload;
use codex_app_server_protocol::ThreadStatus;
use codex_app_server_protocol::Turn;
use codex_app_server_protocol::UserInput;
use codex_protocol::items::INTER_AGENT_COMMUNICATION_ITEM_PREFIX;
use codex_protocol::models::FunctionCallOutputBody;
use codex_utils_path_uri::EnvironmentPathUri;
use codex_utils_path_uri::LegacyAppPathString;
use serde_json::Value;
use serde_json::json;
use std::borrow::Cow;
use std::collections::HashMap;

#[path = "thread_tool_output_budget.rs"]
mod budget;
#[path = "thread_tool_requests.rs"]
pub mod requests;
pub use budget::MAX_RESPONSE_BYTES;
pub use budget::serialize;

const DEFAULT_OUTPUT_CHARS: usize = 2_000;
pub const READ_ITEMS_PER_TURN: u32 = 20;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ReadOutput {
    Tui,
    Desktop,
}

pub fn is_model_visible(item: &ThreadItemPayload) -> bool {
    item.as_context_activity().is_none()
        && !matches!(item, ThreadItemPayload::InterAgentMessage { .. })
        && !matches!(item, ThreadItemPayload::CollabAgentToolCall { id, .. }
            if id.starts_with(INTER_AGENT_COMMUNICATION_ITEM_PREFIX))
}

fn parse_delegated_prompt(prompt: &str) -> Option<(String, String)> {
    let delegation = prompt.strip_prefix("<codex_delegation>\n  <source_thread_id>")?;
    let (source, delegated) = delegation.split_once("</source_thread_id>\n  <input>")?;
    let delegated = delegated.strip_suffix("</input>\n</codex_delegation>")?;
    let unescape = |value: &str| {
        value
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&amp;", "&")
    };
    Some((unescape(source), unescape(delegated)))
}

pub fn parse_delegated_tool_output(item: &ThreadItemPayload) -> Option<(String, String)> {
    let ThreadItemPayload::FunctionCallOutput {
        name,
        namespace,
        output,
        kind,
        ..
    } = item
    else {
        return None;
    };
    if !matches!(namespace.as_deref(), Some("codex_tui" | "codex_app"))
        || !matches!(name.as_str(), "create_thread" | "send_message_to_thread")
    {
        return None;
    }
    match (kind, output) {
        (Some(FunctionCallOutputKind::Delegation), FunctionCallOutputBody::Text(text)) => {
            parse_delegated_prompt(text)
        }
        (None, _) => parse_delegated_prompt(output.to_text().as_deref()?),
        (Some(FunctionCallOutputKind::Delegation), FunctionCallOutputBody::ContentItems(_))
        | (Some(FunctionCallOutputKind::Automation | FunctionCallOutputKind::ToolResult), _) => {
            None
        }
    }
}

pub fn marked_delegation_text(item: &ThreadItemPayload) -> Option<Cow<'_, str>> {
    let ThreadItemPayload::FunctionCallOutput {
        kind: Some(FunctionCallOutputKind::Delegation),
        output: FunctionCallOutputBody::Text(text),
        ..
    } = item
    else {
        return None;
    };
    let prompt = codex_state::delegation_input(text)
        .map(Cow::Owned)
        .unwrap_or(Cow::Borrowed(text.as_str()));
    (!prompt.trim().is_empty()).then_some(prompt)
}

pub fn thread_summary(thread: &Thread) -> Value {
    json!({
        "id": thread.id,
        "kind": "codex",
        "projectId": thread.project_id,
        "title": thread.name.as_deref().map(|title| truncate(title, DEFAULT_OUTPUT_CHARS)),
        "summary": truncate(&thread.preview, /*limit*/ 300),
        "status": match &thread.status {
            ThreadStatus::Idle => "idle",
            ThreadStatus::NotLoaded => "notLoaded",
            ThreadStatus::SystemError => "systemError",
            ThreadStatus::Active { .. } => "active",
        },
        "cwd": thread.cwd,
        "updatedAt": thread.updated_at
    })
}

pub fn summarize_turn(
    turn: &Turn,
    format: ReadOutput,
    include_outputs: bool,
    output_chars: usize,
    item_limit: u32,
    owners: &mut HashMap<String, usize>,
) -> Value {
    // Compare owners within this response without exporting another chat's selectors.
    let mut note_owner = |item: &mut Value, file: Option<&EnvironmentPathUri>| {
        if let Some(file) = file {
            let next = owners.len() + 1;
            let owner = file.environment_id().to_owned();
            item["ownerGroup"] = json!(owners.entry(owner).or_insert(next));
        }
    };
    let mut items: Vec<Value> = turn
        .item_payloads()
        .rev()
        .filter(|item| is_model_visible(item))
        .map(|item| match item {
            ThreadItemPayload::UserMessage { id, content, .. } => json!({
                "type": "userMessage",
                "id": id,
                "content": content.iter().map(|input| match input {
                    UserInput::Text { text, .. } => {
                        let mut input = json!({"type": "text", "text": truncate(text, DEFAULT_OUTPUT_CHARS)});
                        if let Some((source_thread_id, delegated)) = parse_delegated_prompt(text)
                        {
                            input["codexDelegation"] = json!({
                                "sourceThreadId": source_thread_id,
                                "input": truncate(&delegated, DEFAULT_OUTPUT_CHARS)
                            });
                        }
                        input
                    }
                    UserInput::Image {
                        image: ImageReference::Inline { url },
                        ..
                    } => json!({"type": "image", "url": url}),
                    UserInput::Image {
                        image: ImageReference::File { file_id },
                        ..
                    } => json!({"type": "image", "fileId": file_id}),
                    UserInput::LocalImage { path, .. } => json!({"type": "localImage", "path": path}),
                    UserInput::Audio { audio: AudioReference::Inline { url } } => json!({"type": "audio", "url": url}),
                    UserInput::Audio {
                        audio: AudioReference::File { file_id, .. },
                    } => json!({"type": "audio", "fileId": file_id}),
                    UserInput::LocalAudio { path } => json!({"type": "localAudio", "path": path}),
                    UserInput::Skill { name, path } => json!({"type": "skill", "name": name, "path": path}),
                    UserInput::Mention { name, path } => json!({"type": "mention", "name": name, "path": path}),
                }).collect::<Vec<_>>()
            }),
            ThreadItemPayload::HookPrompt { id, fragments } => json!({
                "type": "hookPrompt", "id": id, "fragmentCount": fragments.len()
            }),
            ThreadItemPayload::FunctionCallOutput {
                id,
                name,
                namespace,
                output,
                ..
            } => {
                let mut summary = json!({
                    "type": "functionCallOutput", "id": id, "name": name, "namespace": namespace
                });
                if let Some((source_thread_id, delegated)) = parse_delegated_tool_output(item)
                {
                    summary["codexDelegation"] = json!({
                        "sourceThreadId": source_thread_id,
                        "input": truncate(&delegated, DEFAULT_OUTPUT_CHARS)
                    });
                } else if let Some(prompt) = marked_delegation_text(item) {
                    summary["prompt"] = json!(truncate(&prompt, DEFAULT_OUTPUT_CHARS));
                }
                if include_outputs {
                    summary["output"] = output_summary(
                        output.to_text().as_deref().unwrap_or("[non-text output]"),
                        output_chars,
                    );
                }
                summary
            }
            ThreadItemPayload::AgentMessage { id, text, phase, .. } => json!({
                "type": "agentMessage", "id": id, "text": text, "phase": phase
            }),
            ThreadItemPayload::Plan { id, text } => json!({
                "type": "plan", "id": id, "text": truncate(text, DEFAULT_OUTPUT_CHARS)
            }),
            ThreadItemPayload::Reasoning {
                id,
                summary,
                content,
            } => {
                let mut item = json!({
                    "type": "reasoning",
                    "id": id,
                    "summary": summary.iter().map(|text| truncate(text, DEFAULT_OUTPUT_CHARS)).collect::<Vec<_>>()
                });
                if include_outputs {
                    item["content"] = json!(
                        content.iter().map(|text| output_summary(text, output_chars)).collect::<Vec<_>>()
                    );
                }
                item
            }
            ThreadItemPayload::CommandExecution {
                id,
                command,
                cwd,
                aggregated_output,
                exit_code,
                status,
                duration_ms,
                ..
            } => {
                let mut item = json!({
                    "type": "commandExecution",
                    "id": id,
                    "cwd": cwd,
                    "exitCode": exit_code,
                    "status": status,
                    "durationMs": duration_ms
                });
                match format {
                    ReadOutput::Tui => item["command"] = json!(truncate(command, DEFAULT_OUTPUT_CHARS)),
                    ReadOutput::Desktop => {
                        if let Some(prefix) = char_prefix(command, output_chars) {
                            item["command"] = json!(prefix);
                            item["commandTruncated"] = Value::Bool(true);
                        } else {
                            item["command"] = json!(command);
                        }
                    }
                }
                if include_outputs && let Some(output) = aggregated_output {
                    item["output"] = output_summary(output, output_chars);
                }
                item
            }
            ThreadItemPayload::FileChange {
                id,
                changes,
                status,
            } => json!({
                "type": "fileChange",
                "id": id,
                "status": status,
                "changes": changes.iter().map(|change| {
                    // Link the two sides of a rename without exporting the source chat's selector.
                    let kind = match &change.kind {
                        PatchChangeKind::Update { move_path, .. } => json!({"type": "update", "move_path": move_path}),
                        kind => json!(kind),
                    };
                    let mut item = json!({"path": change.path, "kind": kind});
                    let owner = change.path_uri.as_ref().or(change.move_path_uri());
                    note_owner(&mut item, owner);
                    if include_outputs {
                        item["diff"] = output_summary(&change.diff, output_chars);
                    }
                    item
                }).collect::<Vec<_>>()
            }),
            ThreadItemPayload::McpToolCall {
                id,
                server,
                tool,
                status,
                arguments,
                duration_ms,
                ..
            } => {
                let mut item = json!({
                    "type": "mcpToolCall", "id": id, "server": server, "tool": tool,
                    "status": status, "durationMs": duration_ms
                });
                describe_arguments(&mut item, arguments, format, output_chars);
                item
            }
            ThreadItemPayload::DynamicToolCall {
                id,
                namespace,
                tool,
                arguments,
                status,
                success,
                duration_ms,
                ..
            } => {
                let mut item = json!({
                    "type": "dynamicToolCall", "id": id, "tool": tool, "status": status,
                    "success": success, "durationMs": duration_ms
                });
                if format == ReadOutput::Tui {
                    item["namespace"] = json!(namespace);
                }
                describe_arguments(&mut item, arguments, format, output_chars);
                item
            }
            ThreadItemPayload::CollabAgentToolCall {
                id,
                tool,
                status,
                sender_thread_id,
                receiver_thread_ids,
                prompt,
                model,
                reasoning_effort,
                ..
            } => {
                let mut item = json!({
                    "type": "collabAgentToolCall", "id": id, "tool": tool,
                    "status": status, "senderThreadId": sender_thread_id,
                    "receiverThreadIds": receiver_thread_ids, "prompt": prompt,
                    "model": model, "reasoningEffort": reasoning_effort
                });
                if format == ReadOutput::Desktop
                    && let Some(prefix) = prompt.as_deref().and_then(|prompt| char_prefix(prompt, output_chars))
                {
                    item["prompt"] = json!(prefix);
                    item["promptTruncated"] = Value::Bool(true);
                }
                item
            }
            ThreadItemPayload::InterAgentMessage { .. } => unreachable!("display-only item"),
            ThreadItemPayload::SubAgentActivity {
                id,
                kind,
                agent_thread_id,
                agent_path,
                ..
            } => json!({
                "type": "subAgentActivity", "id": id, "kind": kind,
                "agentThreadId": agent_thread_id, "agentPath": agent_path
            }),
            ThreadItemPayload::WebSearch(item) => json!({
                "type": "webSearch", "id": item.id,
                "query": truncate(&item.query, DEFAULT_OUTPUT_CHARS), "action": item.action
            }),
            ThreadItemPayload::ImageView { id, path, path_uri } => {
                let mut image = json!({"type": "imageView", "id": id});
                // A display label or byte-escaped URL is not a native tool argument.
                if path.infer_absolute_path_convention().is_some() {
                    image["path"] = json!(path);
                } else {
                    image["displayPath"] = json!(path);
                }
                note_owner(&mut image, path_uri.as_ref());
                image
            }
            ThreadItemPayload::Sleep(item) => json!({
                "type": "sleep", "id": item.id, "durationMs": item.duration_ms
            }),
            ThreadItemPayload::ImageGeneration(item) => {
                let mut image = json!({
                    "type": "imageGeneration", "id": item.id, "status": item.status,
                    "revisedPrompt": item.revised_prompt.as_deref().map(|prompt| truncate(prompt, DEFAULT_OUTPUT_CHARS)),
                    "savedPath": item.saved_path
                });
                // Keep native spellings, not a different chat's registered owner label.
                if let Some(display) = item.saved_path_display.as_deref()
                    && LegacyAppPathString::from_string(display).infer_absolute_path_convention().is_some()
                {
                    image["savedPathDisplay"] = json!(display);
                } else if item.saved_path.is_none() && let Some(uri) = &item.saved_path_uri {
                    image["savedPathDisplay"] = json!(uri.path());
                }
                note_owner(&mut image, item.saved_path_uri.as_deref());
                if include_outputs {
                    match &item.image {
                        GeneratedImageRef::Inline { result } => {
                            image["result"] = output_summary(result, output_chars);
                        }
                        GeneratedImageRef::File { file_id } => {
                            image["fileId"] = Value::String(file_id.clone());
                        }
                    }
                }
                image
            }
            ThreadItemPayload::EnteredReviewMode { id, review } => json!({
                "type": "enteredReviewMode", "id": id, "review": truncate(review, DEFAULT_OUTPUT_CHARS)
            }),
            ThreadItemPayload::ExitedReviewMode { id, review } => json!({
                "type": "exitedReviewMode", "id": id, "review": truncate(review, DEFAULT_OUTPUT_CHARS)
            }),
            ThreadItemPayload::ContextCompaction { id } => json!({
                "type": "contextCompaction", "id": id
            }),
        })
        .take(item_limit as usize)
        .collect();
    items.reverse();
    json!({
        "id": turn.id,
        "status": turn.status,
        "error": turn.error.as_ref().map(|error| json!({
            "message": error.message,
            "additionalDetails": error.additional_details
        })),
        "startedAt": turn.started_at,
        "completedAt": turn.completed_at,
        "durationMs": turn.duration_ms,
        "items": items
    })
}

fn describe_arguments(item: &mut Value, arguments: &Value, format: ReadOutput, limit: usize) {
    if format == ReadOutput::Desktop {
        let text = arguments.to_string();
        if char_prefix(&text, limit).is_some() {
            item["argumentsPreview"] = output_summary(&text, limit);
            return;
        }
    }
    item["arguments"] = arguments.clone();
}

fn char_prefix(text: &str, limit: usize) -> Option<&str> {
    text.char_indices().nth(limit).map(|(end, _)| &text[..end])
}

fn output_summary(text: &str, limit: usize) -> Value {
    let original_chars = text.chars().count();
    if original_chars <= limit {
        json!({"text": text, "truncated": false})
    } else {
        json!({
            "text": text.chars().take(limit).collect::<String>(),
            "truncated": true,
            "originalChars": original_chars
        })
    }
}

pub fn truncate(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_string();
    }
    if limit == 0 {
        return String::new();
    }
    format!("{}…", text.chars().take(limit - 1).collect::<String>())
}

pub fn wait_snapshot(
    thread: &Thread,
    latest_turn: Option<&Turn>,
    latest_items: Option<&[ThreadItemEntry]>,
    after_cursor: Option<&str>,
) -> Result<(Value, Option<Value>), String> {
    let mut latest_items = latest_items
        .into_iter()
        .flatten()
        .filter(|entry| is_model_visible(&entry.item.payload));
    let cursor = serde_json::to_string(&json!({
        "updatedAt": thread.updated_at,
        "status": thread.status,
        "turnId": latest_turn.map(|turn| &turn.id),
        "turnStatus": latest_turn.map(|turn| &turn.status),
        "latestItemId": latest_items.clone().next()
            .map(|entry| entry.item.id())
    }))
    .map_err(|error| error.to_string())?;
    let changed = after_cursor != Some(cursor.as_str());
    let wake = match (&thread.status, latest_turn) {
        (ThreadStatus::Idle, Some(turn))
            if changed && turn.status != codex_app_server_protocol::TurnStatus::InProgress =>
        {
            Some(json!({
                "threadId": thread.id,
                "reason": "turnCompleted",
                "turnId": turn.id
            }))
        }
        (ThreadStatus::Idle, Some(_)) => None,
        (ThreadStatus::Idle, None) | (ThreadStatus::NotLoaded | ThreadStatus::SystemError, _) => {
            Some(json!({
                "threadId": thread.id,
                "reason": "inactiveStatus"
            }))
        }
        (ThreadStatus::Active { active_flags }, _) if !active_flags.is_empty() => Some(json!({
            "threadId": thread.id,
            "reason": "actionableStatus"
        })),
        (ThreadStatus::Active { .. }, _) => None,
    };
    let latest_assistant_message = latest_turn.and_then(|turn| {
        turn.item_payloads().rev().find_map(|item| match item {
            ThreadItemPayload::AgentMessage {
                id, text, phase, ..
            } => Some(json!({
                "id": id,
                "turnId": turn.id,
                "phase": phase,
                "text": text
            })),
            _ => None,
        })
    });
    let latest_tool_marker = latest_turn.and_then(|turn| {
        latest_items.find_map(|entry| match &entry.item.payload {
            ThreadItemPayload::CommandExecution { id, status, .. } => Some(json!({
                "id": id, "turnId": turn.id, "type": "commandExecution",
                "name": "commandExecution", "status": status
            })),
            ThreadItemPayload::FileChange { id, status, .. } => Some(json!({
                "id": id, "turnId": turn.id, "type": "fileChange",
                "name": "fileChange", "status": status
            })),
            ThreadItemPayload::ImageGeneration(item) => Some(json!({
                "id": item.id, "turnId": turn.id, "type": "imageGeneration",
                "name": "imageGeneration", "status": item.status
            })),
            ThreadItemPayload::McpToolCall {
                id, tool, status, ..
            } => Some(json!({
                "id": id, "turnId": turn.id, "type": "mcpToolCall",
                "name": tool, "status": status
            })),
            ThreadItemPayload::DynamicToolCall {
                id, tool, status, ..
            } => Some(json!({
                "id": id, "turnId": turn.id, "type": "dynamicToolCall",
                "name": tool, "status": status
            })),
            ThreadItemPayload::CollabAgentToolCall {
                id, tool, status, ..
            } => Some(json!({
                "id": id, "turnId": turn.id, "type": "collabAgentToolCall",
                "name": tool, "status": status
            })),
            ThreadItemPayload::Sleep(item) => Some(json!({
                "id": item.id, "turnId": turn.id, "type": "sleep",
                "name": "sleep", "status": null
            })),
            ThreadItemPayload::WebSearch(item) => Some(json!({
                "id": item.id, "turnId": turn.id, "type": "webSearch",
                "name": "webSearch", "status": null
            })),
            ThreadItemPayload::InterAgentMessage { .. }
            | ThreadItemPayload::UserMessage { .. }
            | ThreadItemPayload::FunctionCallOutput { .. }
            | ThreadItemPayload::HookPrompt { .. }
            | ThreadItemPayload::AgentMessage { .. }
            | ThreadItemPayload::Plan { .. }
            | ThreadItemPayload::Reasoning { .. }
            | ThreadItemPayload::SubAgentActivity { .. }
            | ThreadItemPayload::ImageView { .. }
            | ThreadItemPayload::EnteredReviewMode { .. }
            | ThreadItemPayload::ExitedReviewMode { .. }
            | ThreadItemPayload::ContextCompaction { .. } => None,
        })
    });
    let poll = json!({
        "schemaVersion": 1,
        "thread": {"id": thread.id, "status": thread.status},
        "cursor": cursor,
        "revision": thread.updated_at,
        "changed": changed,
        "latestTurn": latest_turn.map(|turn| json!({
            "id": turn.id,
            "status": turn.status,
            "error": turn.error.as_ref().map(|error| json!({"message": error.message})),
            "startedAt": turn.started_at,
            "completedAt": turn.completed_at,
            "durationMs": turn.duration_ms
        })),
        "latestAssistantMessageId": latest_assistant_message.as_ref().map(|message| &message["id"]),
        "latestAssistantMessage": if changed {
            latest_assistant_message
        } else {
            None
        },
        "latestToolMarkerId": latest_tool_marker.as_ref().map(|marker| &marker["id"]),
        "latestToolMarker": if changed { latest_tool_marker } else { None }
    });
    Ok((poll, wake))
}
