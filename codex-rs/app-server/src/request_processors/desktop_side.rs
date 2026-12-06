use codex_core::config::Config;
use codex_protocol::models::ContentItem;
use codex_protocol::models::ResponseItem;
use codex_protocol::protocol::ThreadSource;
// Desktop 26.1027.51404 supplies these complete blocks, but no structured side marker.
// Unknown client wording deliberately retains ordinary thread behavior.
const DEVELOPER_BLOCK: &str = include_str!("desktop_side_instructions.txt");
const BOUNDARY: &str = include_str!("desktop_side_boundary.txt");

pub(super) fn apply_instructions(
    instructions: Option<&str>,
    config: &mut Config,
    thread_source: &mut Option<ThreadSource>,
    origin: SideOrigin,
) -> Option<ResponseItem> {
    let instructions = instructions?;
    let side_block_offset =
        instructions
            .match_indices(DEVELOPER_BLOCK)
            .find_map(|(offset, block)| {
                let end = offset + block.len();
                ((offset == 0 || instructions[..offset].ends_with("\n\n"))
                    && (end == instructions.len() || instructions[end..].starts_with("\n\n")))
                .then_some(offset)
            });
    let side_block_offset = side_block_offset?;
    // TUI owns deletion of its Side attachments, not Desktop's.
    *thread_source = Some(ThreadSource::Feature(
        ThreadSource::DESKTOP_SIDE_CHAT_SOURCE.to_string(),
    ));
    let prompt = config
        .side_prompt
        .as_deref()
        .filter(|text| !text.trim().is_empty())?;
    let mut instructions = instructions.to_string();
    instructions.insert_str(side_block_offset, &format!("{prompt}\n\n"));
    config.developer_instructions = Some(instructions);
    // Inherited context skips initial developer instructions. Append the prompt with the boundary.
    matches!(origin, SideOrigin::Fork).then(|| ResponseItem::Message {
        status: None,
        encrypted_content: None,
        id: None,
        role: "developer".to_string(),
        content: vec![ContentItem::InputText {
            text: format!("{prompt}\n\n{DEVELOPER_BLOCK}"),
        }]
        .into(),
        phase: None,
        internal_chat_message_metadata_passthrough: None,
    })
}

pub(super) fn is_desktop_side_boundary(item: &ResponseItem) -> bool {
    matches!(item, ResponseItem::Message { role, content, encrypted_content: None, .. }
        if role == "user" && matches!(content.as_slice(),
            [ContentItem::InputText { text }]
                if text.strip_prefix(BOUNDARY).is_some_and(|tail|
                    tail.is_empty() || tail.starts_with("\n\n"))))
}

/// Native Side receives a separate bounded seed; retain the recognized marker without the
/// client-appended parent reference paragraphs.
pub(super) fn strip_boundary_reference(item: &mut ResponseItem) {
    if let ResponseItem::Message { content, .. } = item {
        *content = vec![ContentItem::InputText {
            text: BOUNDARY.to_owned(),
        }]
        .into();
    }
}

pub(super) enum SideOrigin {
    Start,
    Fork,
}
