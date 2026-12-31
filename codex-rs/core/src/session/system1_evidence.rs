use super::input_queue::TurnInput;
use codex_history::ResponseItemEnvelope;
use codex_protocol::models::FunctionCallOutputBody;
use codex_protocol::models::FunctionCallOutputContentItem;
use codex_protocol::models::ImageReference;
use codex_protocol::models::ResponseItem;
use codex_user_input::ResolvedUserInput;
use codex_utils_image::PromptImageDecoder;
use codex_utils_image::PromptImageMode;
use codex_utils_image::PromptImageResizeLimits;
use codex_utils_image::data_url_from_bytes;
use codex_utils_image::load_data_url_for_prompt_uncached;
use std::io::Cursor;
use std::sync::Arc;
use std::sync::OnceLock;
use tokio_util::task::AbortOnDropHandle;

const MAX_IMAGE_DATA_URL_BYTES: usize = 4 * 1024 * 1024;
const MAX_LOCAL_IMAGE_BYTES: usize =
    (MAX_IMAGE_DATA_URL_BYTES - "data:image/jpeg;base64,".len()) / 4 * 3;
const MAX_IMAGE_CANDIDATE_BYTES: usize = 2 * MAX_IMAGE_DATA_URL_BYTES;

pub(super) struct System1Image {
    candidates: Vec<ImageCandidate>,
}

struct ImageCandidate {
    source: ImageSource,
    // The connection is fixed for the session, including its target image dimensions.
    prepared: OnceLock<Option<String>>,
}

enum ImageSource {
    Inline(Arc<ImageReference>),
    Local {
        mime: &'static str,
        bytes: Arc<[u8]>,
    },
}

impl System1Image {
    #[tracing::instrument(skip_all)]
    pub(super) async fn prepare(
        self: &Arc<Self>,
        minimum_side: u32,
    ) -> Result<&[String], tokio::task::JoinError> {
        for (index, candidate) in self.candidates.iter().enumerate() {
            if candidate.prepared.get().is_none() {
                let image = Arc::clone(self);
                AbortOnDropHandle::new(tokio::task::spawn_blocking(move || {
                    let candidate = &image.candidates[index];
                    candidate
                        .prepared
                        .get_or_init(|| candidate.prepare(minimum_side));
                }))
                .await?;
            }
            if let Some(prepared) = candidate.prepared.get().and_then(Option::as_ref) {
                return Ok(std::slice::from_ref(prepared));
            }
        }
        Ok(&[])
    }
}

impl ImageCandidate {
    fn prepare(&self, minimum_side: u32) -> Option<String> {
        let source = match &self.source {
            ImageSource::Inline(image) => {
                let ImageReference::Inline { image_url } = image.as_ref() else {
                    unreachable!("System1 only captures inline image references");
                };
                image_url.clone()
            }
            ImageSource::Local { mime, bytes } => data_url_from_bytes(mime, bytes).into(),
        };
        let image = load_data_url_for_prompt_uncached(
            &source,
            PromptImageMode::ResizeWithLimits(PromptImageResizeLimits {
                max_dimension: 1568,
                max_patches: 1024,
            }),
            PromptImageDecoder::Sanitizer,
        )
        .ok()?;
        let url = if image.width < minimum_side || image.height < minimum_side {
            // Pad without distorting the subject. Only decode the already bounded, sanitized copy.
            let mut canvas = image::DynamicImage::new_rgb8(
                image.width.max(minimum_side),
                image.height.max(minimum_side),
            );
            let pixels = image::load_from_memory(&image.bytes).ok()?;
            let x = i64::from((canvas.width() - image.width) / 2);
            let y = i64::from((canvas.height() - image.height) / 2);
            image::imageops::overlay(&mut canvas, &pixels, x, y);
            let mut png = Cursor::new(Vec::new());
            canvas.write_to(&mut png, image::ImageFormat::Png).ok()?;
            data_url_from_bytes("image/png", png.get_ref())
        } else {
            image.into_data_url()
        };
        (url.len() <= MAX_IMAGE_DATA_URL_BYTES).then_some(url)
    }
}

struct EvidenceMessage {
    text: String,
    user: bool,
}

#[derive(Default)]
pub(super) struct System1Evidence {
    original: Option<EvidenceMessage>,
    latest_user: Option<EvidenceMessage>,
    agent_assignment: String,
    agent_steer: String,
    pub(super) encrypted_task_unavailable: bool,
    pub(super) image: Option<Arc<System1Image>>,
}

impl System1Evidence {
    pub(super) fn ingest(&mut self, input: &TurnInput, limit: usize, include_images: bool) {
        let mut text = String::new();
        let user = match input {
            TurnInput::UserInput {
                content, metadata, ..
            } => {
                let mut parts = Vec::new();
                let mut candidates = Vec::new();
                let mut image_bytes_left = MAX_IMAGE_CANDIDATE_BYTES;
                let mut has_media = false;
                for item in content
                    .iter()
                    .take(limit.div_ceil(/*rhs*/ 256).max(/*other*/ 32))
                {
                    if let ResolvedUserInput::Text { text: part, .. } = item {
                        parts.push(part.as_str());
                    } else if item.is_image() {
                        has_media = true;
                        if include_images
                            && metadata.origin.is_user()
                            && let Some((source, bytes)) = decision_image(item, image_bytes_left)
                        {
                            image_bytes_left -= bytes;
                            candidates.push(ImageCandidate {
                                source,
                                prepared: OnceLock::new(),
                            });
                        }
                    }
                }
                append_excerpt(&mut text, &parts, limit / 3);
                if metadata.origin.is_user() && (has_media || text.trim().is_empty()) {
                    self.image =
                        (!candidates.is_empty()).then(|| Arc::new(System1Image { candidates }));
                }
                metadata.origin.is_user()
            }
            TurnInput::InterAgentCommunication(message) => {
                if message.trigger_turn {
                    if message.encrypted_content.is_some() {
                        self.agent_assignment.clear();
                        self.encrypted_task_unavailable = true;
                    } else {
                        append_excerpt(&mut text, &[&message.content], limit / 3);
                        if !text.trim().is_empty() {
                            self.agent_assignment = text;
                            self.encrypted_task_unavailable = false;
                        }
                    }
                } else if message.encrypted_content.is_none() {
                    self.agent_steer.clear();
                    append_excerpt(&mut self.agent_steer, &[&message.content], limit / 3);
                }
                return;
            }
            TurnInput::ResponseItem(_) | TurnInput::FunctionCallOutput { .. } => return,
        };
        if user && (!text.trim().is_empty() || self.image.is_some()) {
            self.encrypted_task_unavailable = false;
        }
        let message = EvidenceMessage { text, user };
        if self.original.is_none() {
            self.original = Some(message);
        } else if user {
            self.latest_user = Some(message);
        } else {
            self.agent_steer = message.text;
        }
    }

    pub(super) fn user_started_turn(&self) -> bool {
        self.agent_assignment.is_empty()
            && self
                .original
                .as_ref()
                .is_some_and(|m| m.user && (!m.text.trim().is_empty() || self.image.is_some()))
    }

    pub(super) fn has_task_text(&self) -> bool {
        !self.agent_assignment.trim().is_empty()
            || self
                .latest_user
                .as_ref()
                .or(self.original.as_ref())
                .map_or_else(
                    || !self.agent_steer.trim().is_empty(),
                    |m| !m.text.trim().is_empty(),
                )
    }

    pub(super) fn render(
        &self,
        turn_id: &str,
        history: &[ResponseItemEnvelope],
        limit: usize,
    ) -> String {
        let item_limit = limit.div_ceil(/*rhs*/ 64).max(/*other*/ 128);
        let part_limit = limit.div_ceil(/*rhs*/ 256).max(/*other*/ 32);
        let history = &history[history.len().saturating_sub(item_limit)..];
        let mut text = String::with_capacity(limit.min(2048));
        let original = self.original.as_ref();
        let latest = self.latest_user.as_ref().or(original.filter(|m| m.user));
        if let Some(message) = latest {
            append_text(&mut text, "Latest user message:\n", limit);
            append_text(
                &mut text,
                if message.text.trim().is_empty() {
                    "[Attachment; no text.]"
                } else {
                    &message.text
                },
                limit,
            );
        }
        if let Some(message) =
            original.filter(|m| latest.is_none_or(|latest| latest.text != m.text))
        {
            if !text.is_empty() {
                append_text(&mut text, "\n", limit);
            }
            append_text(&mut text, "Original task:\n", limit);
            append_text(
                &mut text,
                if message.text.trim().is_empty() {
                    "[Attachment; no text.]"
                } else {
                    &message.text
                },
                limit,
            );
        }
        if !self.agent_assignment.is_empty() {
            if !text.is_empty() {
                append_text(&mut text, "\n", limit);
            }
            append_text(&mut text, "Agent assignment:\n", limit);
            append_text(&mut text, &self.agent_assignment, limit);
        }
        if !self.agent_steer.is_empty() {
            append_text(&mut text, "\nLatest task update:\n", limit);
            append_text(&mut text, &self.agent_steer, limit);
        }
        let mut excerpts = [
            ("\nLatest tool output:\n", 2048),
            ("\nPrevious tool output:\n", 1024),
            ("\nEarlier tool output:\n", 1024),
        ]
        .into_iter();
        for envelope in history.iter().rev() {
            if envelope
                .metadata
                .as_ref()
                .is_some_and(|m| m.compaction_output || m.additional_context_tool_output)
            {
                continue;
            }
            let (ResponseItem::FunctionCallOutput { output, .. }
            | ResponseItem::CustomToolCallOutput { output, .. }) = envelope.item.as_ref()
            else {
                continue;
            };
            let Some((header, bytes)) = excerpts.next() else {
                break;
            };
            if text.len() + header.len() >= limit || envelope.item.turn_id() != Some(turn_id) {
                break;
            }
            let mut parts = Vec::new();
            match &output.body {
                FunctionCallOutputBody::Text(value) => parts.push(value.as_str()),
                FunctionCallOutputBody::ContentItems(items) => {
                    for item in items.iter().take(part_limit) {
                        if let FunctionCallOutputContentItem::InputText { text } = item {
                            parts.push(text.as_str());
                        }
                    }
                }
            }
            if parts.iter().all(|part| part.is_empty()) {
                break;
            }
            text.push_str(header);
            let end = limit.min(text.len() + bytes);
            append_excerpt(&mut text, &parts, end);
        }
        text
    }
}

fn decision_image(input: &ResolvedUserInput, bytes_left: usize) -> Option<(ImageSource, usize)> {
    match input {
        ResolvedUserInput::Image { image, .. } => {
            let ImageReference::Inline { image_url } = image.as_ref() else {
                return None;
            };
            let len = image_url.len();
            (len <= MAX_IMAGE_DATA_URL_BYTES.min(bytes_left)
                && (image_url.starts_with("data:image/png;base64,iVBORw0KGgo")
                    || image_url.starts_with("data:image/jpeg;base64,/9j/")))
            .then(|| (ImageSource::Inline(Arc::clone(image)), len))
        }
        ResolvedUserInput::LocalImage {
            bytes: Ok(bytes), ..
        } if bytes.len() <= MAX_LOCAL_IMAGE_BYTES.min(bytes_left) => {
            let mime = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
                "image/png"
            } else if bytes.starts_with(b"\xff\xd8\xff") {
                "image/jpeg"
            } else {
                return None;
            };
            Some((
                ImageSource::Local {
                    mime,
                    bytes: Arc::clone(bytes),
                },
                bytes.len(),
            ))
        }
        _ => None,
    }
}

fn append_text(output: &mut String, text: &str, limit: usize) {
    let remaining = limit.saturating_sub(output.len());
    output.push_str(&text[..text.floor_char_boundary(remaining)]);
}

fn append_excerpt(output: &mut String, parts: &[&str], limit: usize) {
    const MARKER: &str = "\n[truncated]\n";
    let size = parts.iter().map(|s| s.len()).sum::<usize>();
    let start = output.len();
    let budget = limit - start;
    output.reserve(size.min(budget));
    if size <= budget || budget < MARKER.len() {
        for part in parts {
            append_text(output, part, limit);
        }
        return;
    }
    let keep = budget - MARKER.len();
    let head = keep / 2;
    let mut skip = size - (keep - head);
    for part in parts {
        append_text(output, part, start + head);
    }
    let split = output.len();
    output.push_str(MARKER);
    for part in parts {
        if skip >= part.len() {
            skip -= part.len();
        } else {
            output.push_str(&part[part.ceil_char_boundary(skip)..]);
            skip = 0;
        }
    }
    if output[start..split].trim().is_empty() && output[split + MARKER.len()..].trim().is_empty() {
        output.truncate(start);
    }
}

#[cfg(test)]
#[path = "system1_evidence_tests.rs"]
mod tests;
