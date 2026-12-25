//! Adapts messages from agents and other chats for providers that reject OpenAI's item types.

use crate::agent_communication::CHAT_MESSAGE_LABEL;
use codex_protocol::models::ContentItem;
use codex_protocol::models::FunctionCallOutputBody;
use codex_protocol::models::FunctionCallOutputContentItem;
use codex_protocol::models::ResponseItem;
use codex_protocol::models::plaintext_agent_message_content;
use std::sync::Arc;

/// Returns a user message for input without a matching tool call. Other items stay unchanged.
pub(super) fn project(item: &ResponseItem) -> Option<ResponseItem> {
    match item {
        ResponseItem::AgentMessage {
            author,
            recipient,
            content,
            ..
        } => Some(user_message(
            format!("Message from {author} to {recipient}:\n"),
            &FunctionCallOutputBody::Text(plaintext_agent_message_content(content)?),
        )),
        ResponseItem::FunctionCallOutput {
            call_id: None,
            name: Some(name),
            namespace,
            output,
            ..
        } => {
            let label =
                if codex_state::is_delegation(/*kind*/ None, namespace.as_deref(), name) {
                    format!("{CHAT_MESSAGE_LABEL}\n")
                } else {
                    let namespace = namespace
                        .as_ref()
                        .map_or_else(String::new, |namespace| format!("{namespace}."));
                    format!("Tool output from {namespace}{name}:\n")
                };
            Some(user_message(label, &output.body))
        }
        _ => None,
    }
}

pub(super) fn user_message(label: String, body: &FunctionCallOutputBody) -> ResponseItem {
    let mut content = vec![ContentItem::InputText { text: label }];
    match body {
        FunctionCallOutputBody::Text(text) => {
            content.push(ContentItem::InputText { text: text.clone() });
        }
        FunctionCallOutputBody::ContentItems(items) => {
            content.extend(items.iter().filter_map(|item| match item {
                FunctionCallOutputContentItem::InputText { text } => {
                    Some(ContentItem::InputText { text: text.clone() })
                }
                FunctionCallOutputContentItem::InputImage { image, detail } => {
                    Some(ContentItem::InputImage {
                        image: image.clone(),
                        detail: *detail,
                    })
                }
                FunctionCallOutputContentItem::InputAudio { audio } => {
                    Some(ContentItem::InputAudio {
                        audio: audio.clone(),
                    })
                }
                FunctionCallOutputContentItem::EncryptedContent { .. } => None,
            }));
        }
    }
    ResponseItem::Message {
        id: None,
        role: "user".to_string(),
        content: Arc::new(content),
        status: None,
        phase: None,
        encrypted_content: None,
        internal_chat_message_metadata_passthrough: None,
    }
}
