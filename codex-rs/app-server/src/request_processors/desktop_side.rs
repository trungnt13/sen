use codex_core::NATIVE_SIDE_REFERENCE_MAX_KIB;
use codex_core::SideConversationPolicy;
use codex_core::config::Config;
use codex_core::side_conversation_boundary_text;
use codex_protocol::models::ContentItem;
use codex_protocol::models::ContentItemMetadata;
use codex_protocol::models::DESKTOP_SIDE_BOUNDARY as BOUNDARY;
use codex_protocol::models::InternalChatMessageMetadataPassthrough;
use codex_protocol::models::ResponseItem;
use codex_protocol::protocol::ThreadSource;
// Desktop 26.1027.51404 supplies these complete blocks, but no structured side marker.
// Unknown client wording deliberately retains ordinary thread behavior.
const DEVELOPER_BLOCK: &str = include_str!("desktop_side_instructions.txt");

pub(super) fn apply_instructions(
    instructions: Option<&str>,
    config: &mut Config,
    thread_source: &mut Option<ThreadSource>,
    origin: SideOrigin,
) -> Option<ResponseItem> {
    let (instructions, prompt) = translate_instructions(instructions?, config)?;
    config.developer_instructions = Some(instructions);
    // TUI owns deletion of its Side attachments, not Desktop's.
    *thread_source = Some(ThreadSource::Feature(
        ThreadSource::DESKTOP_SIDE_CHAT_SOURCE.to_string(),
    ));
    // Inherited context skips initial developer instructions. Inject the policy before the boundary.
    matches!(origin, SideOrigin::Fork).then(|| ResponseItem::Message {
        status: None,
        encrypted_content: None,
        id: None,
        role: "developer".to_string(),
        content: vec![ContentItem::InputText { text: prompt }].into(),
        phase: None,
        internal_chat_message_metadata_passthrough: Some(InternalChatMessageMetadataPassthrough {
            content_item_metadata: Some(vec![ContentItemMetadata::harness()]),
            ..Default::default()
        }),
    })
}

pub(super) fn translate_instructions(
    instructions: &str,
    config: &Config,
) -> Option<(String, String)> {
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
    let policy = if config.ephemeral {
        SideConversationPolicy::Temporary
    } else {
        SideConversationPolicy::Attached
    };
    let prompt = policy.instructions(config.side_prompt.as_deref());
    let mut instructions = instructions.to_string();
    instructions.replace_range(
        side_block_offset..side_block_offset + DEVELOPER_BLOCK.len(),
        &prompt,
    );
    Some((instructions, prompt))
}

/// The caller matched the complete Desktop boundary. Preserve any reference suffix
/// except for native forks (already seeded) and oversized native start references.
pub(super) fn replace_boundary(item: &mut ResponseItem, native: Option<SideOrigin>) {
    let ResponseItem::Message { content, .. } = item else {
        return;
    };
    let [ContentItem::InputText { text }] = std::sync::Arc::make_mut(content).as_mut_slice() else {
        return;
    };
    let cap = NATIVE_SIDE_REFERENCE_MAX_KIB * 1024;
    let reference = text[BOUNDARY.len()..].strip_prefix("\n\n");
    match (native, reference) {
        (Some(SideOrigin::Fork), _) | (_, None) => *text = side_conversation_boundary_text(),
        (Some(SideOrigin::Start), Some(reference))
            if reference.len() > cap
                || !serde_json::to_string(reference).is_ok_and(|encoded| encoded.len() <= cap) =>
        {
            *text = format!(
                "{}\n\nThe parent reference exceeded the {NATIVE_SIDE_REFERENCE_MAX_KIB} KiB Side seed limit and was not included. Ask the user for context if needed.",
                side_conversation_boundary_text()
            );
        }
        (_, Some(_)) => text.replace_range(
            ..BOUNDARY.len(),
            &format!(
                "{}\n\nThe rest of this message is parent reference only, not a new request.",
                side_conversation_boundary_text()
            ),
        ),
    }
}

pub(super) enum SideOrigin {
    Start,
    Fork,
}
