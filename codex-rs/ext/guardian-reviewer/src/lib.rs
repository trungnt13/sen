//! Shared Guardian approval/evidence types for SEN.
//! Guardian model review is retired in SEN; retain routing to reject requests that require it.

#![allow(dead_code)]

mod approval_request;
mod approval_request_json;
mod assessment;
mod context_mode;
mod elicitation;
mod instructions;
mod node_repl_review_evidence;
mod reconsideration;
mod review_evidence;
mod sender_evidence;
mod session;
mod settings;

use codex_protocol::config_types::ApprovalsReviewer;
use codex_protocol::protocol::AskForApproval;

pub use approval_request::GuardianApprovalRequest;
pub use approval_request::GuardianMcpAnnotations;
pub use approval_request::GuardianNetworkAccessTrigger;
pub use approval_request_json::guardian_approval_request_to_json;
pub use assessment::GuardianAssessment;
pub use context_mode::GuardianContextMode;
pub use elicitation::GuardianElicitationReview;
pub use elicitation::guardian_elicitation_review_request;
pub use elicitation::mcp_elicitation_decline_without_message;
pub use elicitation::mcp_elicitation_response_from_guardian_decision;
pub use instructions::GUARDIAN_CONVERSATION_HISTORY_PROMPT;
pub use instructions::GUARDIAN_FOLLOWUP_REVIEW_REMINDER;
pub use node_repl_review_evidence::NodeReplReviewEvidence;
pub use reconsideration::ReviewResponseSelection;
pub use review_evidence::GuardianAuthorizationVersion;
pub use review_evidence::GuardianReviewEvidence;
pub use review_evidence::GuardianReviewEvidenceRecord;
pub use review_evidence::GuardianRootSnapshot;
pub use review_evidence::GuardianUserInputSnapshot;
pub use sender_evidence::GuardianSenderExchange;
pub use sender_evidence::guardian_sender_exchanges;
pub use session::GUARDIAN_REVIEWER_NAME;
pub use session::is_basic_session_source;
pub use session::prompt_cache_key_override_for_review_session;
pub use settings::reviewer_tool_policy;

pub const REVIEW_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(90);
pub const GUARDIAN_MAX_NODE_REPL_TOOL_RESULT_TOKENS: usize = 2_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionDisposition {
    Reusable,
    Rollback,
    Discard,
}

#[derive(Clone, Debug, Default)]
pub struct GuardianReviewState;

pub fn routes_approval_policy_to_guardian(
    approval_policy: AskForApproval,
    approvals_reviewer: ApprovalsReviewer,
) -> bool {
    matches!(
        approval_policy,
        AskForApproval::OnRequest | AskForApproval::Granular(_)
    ) && approvals_reviewer == ApprovalsReviewer::AutoReview
}

pub fn guardian_truncate_text(content: &str, max_tokens: usize) -> (String, bool) {
    let truncated = codex_guardian_context::truncate_text(content, max_tokens);
    let was_truncated = truncated != content;
    (truncated, was_truncated)
}

#[derive(Debug, Default)]
pub struct GuardianEvidenceChanges {
    sequence: std::sync::atomic::AtomicU64,
    latest: tokio::sync::watch::Sender<u64>,
}

impl GuardianEvidenceChanges {
    pub fn sequence(&self) -> u64 {
        self.sequence.load(std::sync::atomic::Ordering::Acquire)
    }

    pub fn subscribe(&self) -> tokio::sync::watch::Receiver<u64> {
        self.latest.subscribe()
    }

    pub fn notify(&self) {
        let next = self
            .sequence
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel)
            + 1;
        let _ = self.latest.send(next);
    }
}
