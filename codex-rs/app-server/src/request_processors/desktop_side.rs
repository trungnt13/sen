use codex_core::NATIVE_SIDE_REFERENCE_MAX_KIB;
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

/// Parent-backed forks have a SEN seed; standalone starts only have the client's reference.
pub(super) fn bound_native_reference(item: &mut ResponseItem, origin: SideOrigin) {
    let ResponseItem::Message { content, .. } = item else {
        return;
    };
    let [ContentItem::InputText { text }] = content.as_slice() else {
        return;
    };
    let Some(reference) = text
        .strip_prefix(BOUNDARY)
        .and_then(|tail| tail.strip_prefix("\n\n"))
    else {
        return;
    };
    let cap = NATIVE_SIDE_REFERENCE_MAX_KIB * 1024;
    let text = match origin {
        SideOrigin::Fork => BOUNDARY.to_owned(),
        SideOrigin::Start
            if reference.len() <= cap
                && serde_json::to_string(reference).is_ok_and(|encoded| encoded.len() <= cap) =>
        {
            return;
        }
        SideOrigin::Start => format!(
            "{BOUNDARY}\n\nThe parent reference exceeded the {NATIVE_SIDE_REFERENCE_MAX_KIB} KiB Side seed limit and was not included. Ask the user for context if needed."
        ),
    };
    *content = vec![ContentItem::InputText { text }].into();
}

pub(super) enum SideOrigin {
    Start,
    Fork,
}
