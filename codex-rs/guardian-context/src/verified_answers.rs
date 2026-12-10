use codex_history::RetainedContext;
use codex_history::VerifiedAnswer;

use crate::GuardianRootMessage;

pub struct RenderedVerifiedAnswers {
    pub fragments: Vec<String>,
    pub complete: bool,
}

pub fn render_verified_answers(context: &RetainedContext) -> RenderedVerifiedAnswers {
    RenderedVerifiedAnswers {
        fragments: Vec::new(),
        complete: context.verified_answers_complete(),
    }
}

pub fn render_original_verified_answer(answer: &VerifiedAnswer) -> String {
    answer
        .questions
        .iter()
        .map(|pair| {
            format!(
                "{}{}",
                GuardianRootMessage::Assistant(pair.question.clone()).render(),
                GuardianRootMessage::User(pair.answer.clone()).render()
            )
        })
        .collect::<String>()
}

pub(crate) fn answer_fits(bytes: usize) -> bool {
    bytes <= 12_000
}

#[derive(Clone, PartialEq)]
pub struct TrustedUserAnswer {
    pub(crate) text: String,
    pub(crate) protected: bool,
    pub(crate) answer_bytes: Option<usize>,
}

impl std::fmt::Debug for TrustedUserAnswer {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("TrustedUserAnswer")
            .field("answer_bytes", &self.answer_bytes)
            .finish_non_exhaustive()
    }
}
