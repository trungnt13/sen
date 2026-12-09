use codex_protocol::models::ContentItem;
use codex_protocol::user_input::UserInput;

pub const GUARDIAN_MAX_NODE_REPL_TOOL_RESULT_TOKENS: usize = 6_000;

#[derive(Debug, Default)]
pub struct NodeReplReviewEvidence;

impl NodeReplReviewEvidence {
    pub const MAX_RETAINED_BYTES: usize = 8 * 1024 * 1024;

    pub fn enable_image_capture(&self) {}

    pub fn image_capture_enabled(&self) -> bool {
        false
    }

    pub fn images(&self) -> Vec<ContentItem> {
        Vec::new()
    }

    pub fn record(&self, _tool_name: &str, _cell_id: &str, _call_id: &str, _items: Vec<UserInput>) {
    }

    pub fn record_direct_images(&self, _tool_name: &str, _call_id: &str, _images: Vec<UserInput>) {}
}
