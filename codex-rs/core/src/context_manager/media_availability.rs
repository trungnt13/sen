//! Projects unavailable images and tool audio into placeholders without changing tool attribution.

use std::collections::HashSet;
use std::sync::Arc;

use codex_attachment_store::AttachmentStore;
use codex_context_fragments::UNAVAILABLE_IMAGE_TEXT;
use codex_context_fragments::replace_unavailable_message_images;
use codex_protocol::models::AudioReference;
use codex_protocol::models::ContentItem;
use codex_protocol::models::FunctionCallOutputContentItem;
use codex_protocol::models::ImageReference;
use codex_protocol::models::ResponseItem;
use futures::StreamExt;
use futures::stream;

const MAX_CONCURRENT_FILE_AVAILABILITY_CHECKS: usize = 8;

/// Checks distinct file IDs concurrently and replaces only media the store confirms is unavailable.
pub(crate) async fn replace_unresolvable_media_files<'a>(
    items: impl Iterator<Item = &'a mut Arc<ResponseItem>>,
    store: &dyn AttachmentStore,
) {
    let mut referenced = Vec::new();
    let mut file_ids = HashSet::new();
    for item in items {
        let mut has_file = false;
        match item.as_ref() {
            ResponseItem::Message { content, .. } => {
                for part in content.iter() {
                    if let ContentItem::InputImage {
                        image: ImageReference::File { file_id },
                        ..
                    } = part
                    {
                        has_file = true;
                        file_ids.insert(file_id.clone());
                    }
                }
            }
            ResponseItem::FunctionCallOutput { output, .. }
            | ResponseItem::CustomToolCallOutput { output, .. } => {
                if let Some(content) = output.content_items() {
                    for part in content {
                        if let FunctionCallOutputContentItem::InputImage {
                            image: ImageReference::File { file_id },
                            ..
                        }
                        | FunctionCallOutputContentItem::InputAudio {
                            audio: AudioReference::File { file_id },
                        } = part
                        {
                            has_file = true;
                            file_ids.insert(file_id.clone());
                        }
                    }
                }
            }
            _ => {}
        }
        if has_file {
            referenced.push(item);
        }
    }
    if referenced.is_empty() {
        return;
    }
    let unavailable_file_ids = unavailable_file_ids(file_ids, store).await;
    if unavailable_file_ids.is_empty() {
        return;
    }

    for item in referenced {
        let changes = match item.as_ref() {
            ResponseItem::Message { content, .. } => content.iter().any(|part| matches!(part, ContentItem::InputImage { image: ImageReference::File { file_id }, .. } if unavailable_file_ids.contains(file_id))),
            ResponseItem::FunctionCallOutput { output, .. } | ResponseItem::CustomToolCallOutput { output, .. } => output.content_items().is_some_and(|content| content.iter().any(|part| matches!(part, FunctionCallOutputContentItem::InputImage { image: ImageReference::File { file_id }, .. } | FunctionCallOutputContentItem::InputAudio { audio: AudioReference::File { file_id } } if unavailable_file_ids.contains(file_id)))),
            _ => false,
        };
        if !changes {
            continue;
        }
        let item = Arc::make_mut(item);
        match item {
            ResponseItem::Message { .. } => replace_unavailable_message_images(
                item,
                |image| matches!(image, ImageReference::File { file_id } if unavailable_file_ids.contains(file_id)),
            ),
            ResponseItem::FunctionCallOutput { output, .. }
            | ResponseItem::CustomToolCallOutput { output, .. } => {
                if let Some(content) = output.content_items_mut() {
                    for part in content {
                        let (file_id, placeholder) = match part {
                            FunctionCallOutputContentItem::InputImage {
                                image: ImageReference::File { file_id },
                                ..
                            } => (file_id, UNAVAILABLE_IMAGE_TEXT),
                            FunctionCallOutputContentItem::InputAudio {
                                audio: AudioReference::File { file_id },
                            } => (
                                file_id,
                                "audio content omitted because its file is unavailable",
                            ),
                            _ => continue,
                        };
                        if unavailable_file_ids.contains(file_id) {
                            *part = FunctionCallOutputContentItem::InputText {
                                text: placeholder.into(),
                            };
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

/// Checks deduplicated file IDs through the host attachment store in the supplied order.
pub(crate) fn file_availability_checks<'a>(
    file_ids: impl Iterator<Item = String> + 'a,
    store: &'a dyn AttachmentStore,
) -> impl futures::Stream<Item = (String, bool)> + 'a {
    stream::iter(file_ids)
        .map(move |file_id| async move {
            let resolvable = store.is_resolvable(&file_id).await;
            (file_id, resolvable)
        })
        .buffer_unordered(MAX_CONCURRENT_FILE_AVAILABILITY_CHECKS)
}

async fn unavailable_file_ids(
    file_ids: HashSet<String>,
    store: &dyn AttachmentStore,
) -> HashSet<String> {
    let checks = file_availability_checks(file_ids.into_iter(), store);
    tokio::pin!(checks);
    let mut unavailable_file_ids = HashSet::new();
    while let Some((file_id, resolvable)) = checks.next().await {
        if !resolvable {
            unavailable_file_ids.insert(file_id);
        }
    }
    unavailable_file_ids
}
