use std::borrow::Cow;

use anyhow::Context;
use anyhow::bail;
use codex_history::NativeContextOrigin;
use codex_history::ResponseItemEnvelope;
use codex_protocol::models::AgentMessageInputContent;
use codex_protocol::models::ContentItem;
use codex_protocol::models::ContentItemNamespace;
use codex_protocol::models::ContentItemProvenance;
use codex_protocol::models::ImageReference;
use codex_protocol::models::ResponseItem;
use serde_json::Value;
use serde_json::json;

use super::input;
use crate::context::MultiAgentRoleInstructions;
use crate::context::TokenBudgetReminder;
use crate::context::world_state::ModelCatalogState;
use crate::context::world_state::ToolsState;
use crate::session::TurnInput;
use crate::session::session::Session;

/// Deferred messages remain pending across other history appends and window changes.
/// The delivery cursor advances with the in-flight save, never with a preview.
pub(crate) fn unread_mail(
    items: &[ResponseItemEnvelope],
    through: u64,
) -> impl Iterator<Item = (usize, &ResponseItemEnvelope)> {
    items.iter().enumerate().filter(move |(_, item)| {
        is_deferred_mail(item)
            && item
                .metadata
                .as_ref()
                .and_then(|meta| meta.history_sequence)
                .is_some_and(|seq| seq > through)
    })
}

pub(super) struct PendingMail {
    pub(super) sequence: u64,
    pub(super) after: usize,
    pub(super) value: Value,
}

/// Interleave only the admitted prefix, without promoting mail past a follow-up.
/// Preview, submission and recovery must all use the same order.
pub(super) fn with_mail<'a>(pending: &'a [Value], mail: &'a [PendingMail]) -> Vec<&'a Value> {
    let mut messages = Vec::with_capacity(pending.len() + mail.len());
    let mut start = 0;
    for item in mail {
        let end = item.after.min(pending.len());
        messages.extend(&pending[start..end]);
        messages.push(&item.value);
        start = end;
    }
    messages.extend(&pending[start..]);
    messages
}

/// Fit the final frame, including reminders, with logarithmically many full
/// validations. A rejected head stays pending without blocking ordinary input.
pub(super) fn fit_mail(
    mail: &[PendingMail],
    boundary: Option<&Value>,
    pending: &[Value],
    recovery: Option<&Value>,
    validate: impl Fn(&codex_external_runtime::Prompt) -> anyhow::Result<()>,
) -> anyhow::Result<usize> {
    let fits = |count: usize| {
        let prompt = prompt_content(
            boundary
                .into_iter()
                .chain(with_mail(pending, &mail[..count]))
                .chain(recovery.filter(|_| count > 0)),
        )?;
        validate(&prompt)
    };
    if fits(mail.len()).is_ok() {
        return Ok(mail.len());
    }
    fits(/*count*/ 0)?;
    let mut low = 0;
    let mut high = mail.len();
    while low + 1 < high {
        let middle = low + (high - low) / 2;
        if fits(middle).is_ok() {
            low = middle;
        } else {
            high = middle;
        }
    }
    Ok(low)
}

pub(super) fn ordinary_history(
    items: &[ResponseItemEnvelope],
) -> impl DoubleEndedIterator<Item = &ResponseItem> {
    items
        .iter()
        .filter(|item| !is_deferred_mail(item))
        .map(|item| item.item.as_ref())
}

fn is_deferred_mail(item: &ResponseItemEnvelope) -> bool {
    matches!(item.item.as_ref(), ResponseItem::AgentMessage { .. })
        && item
            .metadata
            .as_ref()
            .is_some_and(|meta| meta.deferred_native_mail)
}

/// Bootstrap instructions can be saved before a native process has accepted any input.
pub(crate) fn has_prior_native_input<'a>(
    mut items: impl Iterator<Item = &'a ResponseItemEnvelope> + Clone,
) -> anyhow::Result<bool> {
    let previous_input = items
        .clone()
        .filter(|item| !is_bootstrap_message(item) && !is_deferred_mail(item))
        .map(|item| item.item.as_ref());
    Ok(
        input_messages_after(previous_input, /*delivered*/ usize::MAX)?.0 != 0
            || items.any(
                |item| matches!(item.item.as_ref(), ResponseItem::Message { role, .. } if role == "assistant"),
            ),
    )
}

// Match each part by its producer's metadata, never by prompt text, position or grouping.
fn is_bootstrap_message(envelope: &ResponseItemEnvelope) -> bool {
    let ResponseItem::Message {
        role,
        content,
        internal_chat_message_metadata_passthrough: Some(metadata),
        ..
    } = envelope.item.as_ref()
    else {
        return false;
    };
    let kinds = metadata.content_item_kinds.as_deref().unwrap_or_default();
    if matches!(kinds, [kind] if kind.as_str() == input::SHELL_CONTEXT_KIND) {
        return true;
    }
    let Some(parts) = &metadata.content_item_metadata else {
        return false;
    };
    if !matches!(role.as_str(), "user" | "developer")
        || content.is_empty()
        || parts.len() != content.len()
        || !content
            .iter()
            .all(|part| matches!(part, ContentItem::InputText { .. }))
    {
        return false;
    }
    parts
        .iter()
        .enumerate()
        .all(|(index, part)| match &part.provenance {
            ContentItemProvenance::Harness { hook: false }
            | ContentItemProvenance::DeveloperInstructions { .. }
            | ContentItemProvenance::Skills
            | ContentItemProvenance::AgentsMd => true,
            ContentItemProvenance::Tool { namespace } if role == "developer" => {
                // Initial tool instructions can change independently of the runtime.
                // The harness records the origin separately from client-supplied part kinds.
                if let Some(meta) = &envelope.metadata {
                    if meta.client_authored {
                        return false;
                    }
                    if let Some(origin) = meta.native_context_origin {
                        return origin == NativeContextOrigin::Initial;
                    }
                }
                // Unmarked history must still have a recognized instruction kind.
                if kinds.len() != parts.len() {
                    return false;
                }
                let kind = kinds[index].as_str();
                match namespace {
                    Some(ContentItemNamespace::ToolSearch) => kind == ToolsState::KIND,
                    Some(_) if kind == ModelCatalogState::KIND => true,
                    _ => matches!(
                        kind,
                        "multi_agent.mode_instructions"
                            | MultiAgentRoleInstructions::KIND
                            | MultiAgentRoleInstructions::RESTRICTED_CHILD_KIND
                    ),
                }
            }
            ContentItemProvenance::Tool { .. }
            | ContentItemProvenance::Harness { hook: true }
            | ContentItemProvenance::Unknown
            | ContentItemProvenance::User => false,
        })
}

pub(super) fn input_messages<'a>(
    items: impl IntoIterator<Item = &'a ResponseItem>,
) -> anyhow::Result<Vec<Value>> {
    Ok(input_messages_after(items, /*delivered*/ 0)?.1)
}

impl Session {
    #[tracing::instrument(level = "trace", skip_all)]
    pub(super) async fn native_input_after(
        &self,
        delivered: usize,
    ) -> anyhow::Result<(usize, Vec<Value>)> {
        let items = self.shared_history_items().await;
        input_messages_after(ordinary_history(&items), delivered)
    }
}

/// Validate the history and count native messages, but materialize only the unread suffix.
pub(super) fn input_messages_after<'a>(
    items: impl IntoIterator<Item = &'a ResponseItem>,
    delivered: usize,
) -> anyhow::Result<(usize, Vec<Value>)> {
    let mut total = 0;
    let mut unread = || {
        total += 1;
        total > delivered
    };
    let mut messages = Vec::new();
    for item in items {
        match item {
            // These warnings travel with a native submission, not the history suffix.
            ResponseItem::Message {
                role,
                internal_chat_message_metadata_passthrough: Some(metadata),
                ..
            } if role == "developer"
                && metadata.content_item_kinds.as_deref().is_some_and(
                    |kinds| matches!(kinds, [kind] if kind.as_str() == TokenBudgetReminder::KIND),
                ) => {}

            ResponseItem::Message {
                content,
                internal_chat_message_metadata_passthrough: Some(metadata),
                ..
            } if metadata.content_item_kinds.as_ref().is_some_and(|kinds| {
                kinds.len() == 1
                    && matches!(
                        kinds[0].as_str(),
                        input::CONTEXT_KIND | input::SHELL_CONTEXT_KIND
                    )
            }) =>
            {
                for part in content.iter() {
                    if let ContentItem::InputText { text } = part
                        && unread()
                    {
                        messages.push(Value::String(text.clone()));
                    }
                }
            }
            ResponseItem::Message {
                role,
                content,
                internal_chat_message_metadata_passthrough: Some(metadata),
                ..
            } if role == "user"
                && metadata
                    .content_item_metadata
                    .as_ref()
                    .is_some_and(|parts| {
                        parts.len() == content.len()
                            && parts
                                .iter()
                                .all(|part| part.provenance == ContentItemProvenance::User)
                    }) =>
            {
                let include = unread();
                if content
                    .iter()
                    .all(|part| matches!(part, ContentItem::InputText { .. }))
                {
                    if !include {
                        continue;
                    }
                    let texts = content
                        .iter()
                        .filter_map(|part| match part {
                            ContentItem::InputText { text } => Some(text.as_str()),
                            _ => None,
                        })
                        .collect::<Vec<_>>();
                    messages.push(Value::String(texts.join("\n")));
                } else {
                    let mut blocks = Vec::new();
                    for part in content.iter() {
                        match part {
                            ContentItem::InputText { text } => {
                                if include && !text.is_empty() {
                                    blocks.push(json!({"type":"text","text":text}));
                                }
                            }
                            ContentItem::InputImage {
                                image: ImageReference::Inline { image_url },
                                ..
                            } => {
                                let (metadata, data) = image_url
                                    .split_once(',')
                                    .context("native image requires a base64 data URL")?;
                                let media_type = metadata
                                    .strip_prefix("data:")
                                    .and_then(|metadata| metadata.strip_suffix(";base64"))
                                    .filter(|media_type| {
                                        matches!(
                                            *media_type,
                                            "image/png" | "image/jpeg" | "image/gif" | "image/webp"
                                        )
                                    })
                                    .context(
                                        "native image requires PNG, JPEG, GIF, or WebP base64 data",
                                    )?;
                                if include {
                                    blocks.push(json!({"type":"image","source":{"type":"base64","media_type":media_type,"data":data}}));
                                }
                            }
                            _ => bail!(
                                "unsupported user history cannot be delivered to the native runtime"
                            ),
                        }
                    }
                    if include {
                        messages.push(Value::Array(blocks));
                    }
                }
            }
            ResponseItem::Message { role, content, .. }
                if matches!(role.as_str(), "developer" | "user") =>
            {
                if !unread() {
                    for part in content.iter() {
                        input::context_text(part)?;
                    }
                    continue;
                }
                let ResponseItem::Message { content, .. } = input::context_item(item)? else {
                    unreachable!("native context is a labeled plaintext message");
                };
                for part in std::sync::Arc::unwrap_or_clone(content) {
                    if let ContentItem::InputText { text } = part {
                        messages.push(Value::String(text));
                    }
                }
            }
            // Native received mail uses AgentMessage; sent mail is an assistant Message.
            ResponseItem::AgentMessage {
                author,
                recipient,
                content,
                ..
            } => {
                let include = unread();
                let mut texts = Vec::new();
                for part in content {
                    let AgentMessageInputContent::InputText { text } = part else {
                        bail!("encrypted agent history cannot be delivered to the native runtime");
                    };
                    if include {
                        texts.push(text.as_str());
                    }
                }
                if include {
                    messages.push(Value::String(format!(
                        "Message from {author} to {recipient}:\n{}",
                        texts.join("\n")
                    )));
                }
            }
            _ => {}
        }
    }
    Ok((total, messages))
}

pub(super) fn prompt_content<'a>(
    messages: impl IntoIterator<Item = &'a Value, IntoIter: Clone>,
) -> anyhow::Result<codex_external_runtime::Prompt> {
    use codex_external_runtime::InputBlock;
    use codex_external_runtime::Prompt;
    let messages = messages.into_iter();
    if messages.clone().all(Value::is_string) {
        return Ok(Prompt::Text(
            messages
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join("\n\n"),
        ));
    }
    let mut blocks = Vec::new();
    for (index, message) in messages.enumerate() {
        if index > 0 {
            blocks.push(InputBlock::Text {
                text: "\n\n".to_owned(),
            });
        }
        match message {
            Value::String(text) if text.is_empty() => {}
            Value::String(text) => blocks.push(InputBlock::Text { text: text.clone() }),
            Value::Array(content) => {
                for block in content {
                    blocks.push(match block["type"].as_str() {
                        Some("text") => InputBlock::Text {
                            text: block["text"]
                                .as_str()
                                .context("invalid saved external text input")?
                                .to_owned(),
                        },
                        Some("image") => InputBlock::Image {
                            mime_type: block["source"]["media_type"]
                                .as_str()
                                .context("invalid saved external image media type")?
                                .to_owned(),
                            data: block["source"]["data"]
                                .as_str()
                                .context("invalid saved external image data")?
                                .to_owned(),
                        },
                        _ => bail!("unsupported saved external input block"),
                    });
                }
            }
            _ => bail!("unsupported saved external input message"),
        }
    }
    Ok(Prompt::Blocks(blocks))
}

pub(super) fn validate_pending_prompt(
    session: &Session,
    messages: &[Value],
    pending: &[TurnInput],
    boundary: Option<&Value>,
    validate: impl FnOnce(&codex_external_runtime::Prompt) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    // Preview normalized pending input before recording it or advancing delivery.
    let items = pending
        .iter()
        .filter(|item| match item {
            TurnInput::InterAgentCommunication(mail) => !mail.deferred_native_mail,
            TurnInput::ResponseItem(item) => !is_deferred_mail(item),
            TurnInput::UserInput { .. } | TurnInput::FunctionCallOutput { .. } => true,
        })
        .map(|item| match item {
            TurnInput::UserInput { content, .. } => {
                Cow::Owned(session.response_item_from_user_input(content))
            }
            TurnInput::ResponseItem(envelope)
            | TurnInput::FunctionCallOutput { item: envelope, .. } => {
                Cow::Borrowed(envelope.item.as_ref())
            }
            TurnInput::InterAgentCommunication(message) => {
                Cow::Owned(message.to_model_input_item())
            }
        })
        .collect::<Vec<_>>();
    let pending = input_messages(items.iter().map(Cow::as_ref))?;
    validate(&prompt_content(
        boundary.into_iter().chain(messages).chain(&pending),
    )?)
}
