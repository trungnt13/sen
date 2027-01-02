//! MCP approval decisions and reviewer routing.

use crate::guardian::GuardianReviewContext;
use crate::guardian::GuardianReviewOptions;
use crate::guardian::decide_approval;
use crate::guardian::new_guardian_review_id;
use crate::guardian::spawn_approval_decision;
use crate::session::session::Session;
use crate::tools::context::ToolError;
use codex_analytics::GuardianApprovalRequestSource;
use codex_config::types::AppToolApproval;
use codex_otel::ToolDecisionSource;
use codex_prompts::ResolvedModelMessages;
use codex_protocol::config_types::ApprovalsReviewer;
use codex_protocol::error::CodexErr;
use codex_protocol::mcp_approval_meta::McpApprovalCancellationReason;
use codex_protocol::openai_models::ModelInfo;
use codex_protocol::protocol::AskForApproval;
use codex_protocol::protocol::ReviewDecision;
use codex_tools::ToolName;
use futures::Future;
use serde::Serialize;
use std::collections::HashMap;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;
use tracing::error;

#[derive(Clone)]
pub(crate) struct ApprovalContext {
    pub(crate) review_context: GuardianReviewContext,
    pub(crate) cancellation_token: Option<CancellationToken>,
    pub(crate) call_id: String,
    pub(crate) tool_name: ToolName,
    pub(crate) strict_auto_review: bool,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub(crate) struct McpApprovalAction {
    pub(crate) id: String,
    pub(crate) environment_id: String,
    pub(crate) server: String,
    #[serde(skip_serializing)]
    pub(crate) server_key: codex_mcp::McpServerKey,
    pub(crate) tool_name: String,
    pub(crate) arguments: Option<serde_json::Value>,
    pub(crate) connector_id: Option<String>,
    pub(crate) connector_name: Option<String>,
    pub(crate) connector_description: Option<String>,
    pub(crate) connected_account_email: Option<String>,
    pub(crate) tool_title: Option<String>,
    pub(crate) tool_description: Option<String>,
    pub(crate) annotations: Option<crate::guardian::GuardianMcpAnnotations>,
    pub(crate) approval_policy: AskForApproval,
    pub(crate) reviewer: ApprovalsReviewer,
    pub(crate) approval_mode: AppToolApproval,
    pub(crate) allow_session_remember: bool,
    pub(crate) allow_persistent_approval: bool,
    #[serde(skip_serializing)]
    pub(crate) prompt_permissions:
        Option<(String, Arc<codex_file_system::FileSystemSandboxContext>)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ApprovalResolutionSource {
    Guardian,
    User,
}

/// Preserves the approval path even when the decision becomes a tool error.
/// The source identifies the reviewer, not the actor that caused cancellation.
#[must_use]
pub(crate) struct ApprovalResult {
    pub(crate) result: Result<ReviewDecision, ToolError>,
    pub(crate) source: Option<ApprovalResolutionSource>,
    pub(crate) cancellation_reason: Option<McpApprovalCancellationReason>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ApprovalResolution {
    pub(crate) decision: ReviewDecision,
    pub(crate) source: ApprovalResolutionSource,
    pub(crate) cancellation_reason: Option<McpApprovalCancellationReason>,
}

impl ApprovalResolution {
    pub(crate) fn user(decision: ReviewDecision) -> Self {
        Self {
            decision,
            source: ApprovalResolutionSource::User,
            cancellation_reason: None,
        }
    }

    fn into_tool_result(self, model_info: &ModelInfo) -> Result<ReviewDecision, ToolError> {
        match self.decision {
            ReviewDecision::ApprovedMcpPolicyAmendment => {
                error!("Tool approval received ApprovedMcpPolicyAmendment");
                Err(ToolError::Rejected(
                    "Error while requesting approval".to_string(),
                ))
            }
            ReviewDecision::Denied { rejection } => Err(ToolError::Rejected(rejection)),
            ReviewDecision::TimedOut => Err(ToolError::Rejected(
                ResolvedModelMessages::from_model(model_info)
                    .auto_review()
                    .timeout_instructions
                    .to_string(),
            )),
            ReviewDecision::Abort => Err(ToolError::Codex(CodexErr::TurnAborted)),
            decision => Ok(decision),
        }
    }
}

impl Session {
    pub(crate) async fn request_approval_with_user_prompt(
        self: &Arc<Self>,
        action: &McpApprovalAction,
        ctx: &ApprovalContext,
        user_prompt: impl Future<Output = ApprovalResolution>,
    ) -> ApprovalResult {
        let resolution = self
            .request_reviewer_approval(action, ctx, user_prompt)
            .await;
        record_resolution(ctx, &resolution);
        let source = Some(resolution.source);
        let cancellation_reason = resolution.cancellation_reason;
        if resolution.decision == ReviewDecision::ApprovedMcpPolicyAmendment {
            return ApprovalResult {
                result: Ok(resolution.decision),
                source,
                cancellation_reason,
            };
        }
        ApprovalResult {
            result: resolution.into_tool_result(ctx.review_context.turn().model_info()),
            source,
            cancellation_reason,
        }
    }

    async fn request_reviewer_approval(
        self: &Arc<Self>,
        action: &McpApprovalAction,
        ctx: &ApprovalContext,
        user_prompt: impl Future<Output = ApprovalResolution>,
    ) -> ApprovalResolution {
        if let Some(decision) = self.request_guardian_approval(action.clone(), ctx).await {
            ApprovalResolution {
                cancellation_reason: (decision == ReviewDecision::Abort)
                    .then_some(McpApprovalCancellationReason::Interrupted),
                decision,
                source: ApprovalResolutionSource::Guardian,
            }
        } else {
            user_prompt.await
        }
    }

    pub(crate) async fn request_guardian_approval(
        self: &Arc<Self>,
        action: McpApprovalAction,
        ctx: &ApprovalContext,
    ) -> Option<ReviewDecision> {
        let mut context = ctx.review_context.clone();
        context.approval_policy = action.approval_policy;
        context.approvals_reviewer = action.reviewer;
        let review_id = new_guardian_review_id();
        let action = crate::guardian::from_approval_action(action, &context);
        let options = GuardianReviewOptions {
            require_guardian: ctx.strict_auto_review,
            plugin_attribution_override: None,
            approval_request_source: GuardianApprovalRequestSource::MainTurn,
            external_cancel: ctx.cancellation_token.clone(),
            require_synchronous_review: false,
        };
        if ctx.cancellation_token.is_some() {
            spawn_approval_decision(Arc::clone(self), context, review_id, action, options)
                .await
                .unwrap_or_else(|_| {
                    Some(ReviewDecision::denied(
                        "automatic approval review could not complete",
                    ))
                })
        } else {
            decide_approval(Arc::clone(self), context, review_id, action, options).await
        }
    }
}

fn record_resolution(ctx: &ApprovalContext, resolution: &ApprovalResolution) {
    let source = match resolution.source {
        ApprovalResolutionSource::Guardian => ToolDecisionSource::AutomatedReviewer,
        ApprovalResolutionSource::User => ToolDecisionSource::User,
    };
    ctx.review_context.turn().session_telemetry.tool_decision(
        &ctx.tool_name,
        &ctx.call_id,
        &resolution.decision,
        Some(source),
    );
}

#[cfg(all(test, unix))]
#[path = "approvals_tests.rs"]
mod tests;
#[derive(Clone, Default, Debug)]
pub(crate) struct ApprovalStore {
    // Store serialized keys for generic caching across requests.
    map: HashMap<String, ReviewDecision>,
}

impl ApprovalStore {
    pub(crate) fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    pub fn get<K>(&self, key: &K) -> Option<ReviewDecision>
    where
        K: Serialize,
    {
        let s = serde_json::to_string(key).ok()?;
        self.map.get(&s).cloned()
    }

    pub fn put<K>(&mut self, key: K, value: ReviewDecision)
    where
        K: Serialize,
    {
        if let Ok(s) = serde_json::to_string(&key) {
            self.map.insert(s, value);
        }
    }
}
