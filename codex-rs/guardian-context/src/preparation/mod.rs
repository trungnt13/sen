pub mod root;

use std::borrow::Cow;

use codex_history::RetainedContext;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ContextBudgeting {
    #[default]
    Fixed,
    Elastic,
}

impl ContextBudgeting {
    pub fn retained_message_view(self, context: &RetainedContext) -> Cow<'_, RetainedContext> {
        if self == Self::Fixed {
            context.fixed_message_view()
        } else {
            Cow::Borrowed(context)
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeReplReviewEvidenceMode {
    Disabled,
    TextOnly,
    Multimodal,
}
