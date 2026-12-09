//! Retired Guardian approval-review host stub for SEN.
//!
//! Automatic model review is disabled. Actions that explicitly require Guardian review
//! fail closed (ReviewDecision::denied); all other actions return None to fall back
//! to the standard user approval flow.

#![allow(dead_code)]

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;

use codex_analytics::GuardianApprovalRequestSource;
use codex_extension_api::ExtensionData;
use codex_http_client::ChatGptRoutingAffinity;
use codex_http_client::HttpClientFactory;
use codex_model_provider::ProviderAuthContext;
use codex_model_provider::SharedModelProvider;
use codex_models_manager::manager::SharedModelsManager;
use codex_protocol::RequestCountry;
use codex_protocol::config_types::ApprovalsReviewer;
use codex_protocol::config_types::Personality;
use codex_protocol::config_types::ReasoningSummary;
use codex_protocol::error::CodexErr;
use codex_protocol::error::Result as CodexResult;
use codex_protocol::items::ModelInvocationContext;
use codex_protocol::models::ResponseItem;
use codex_protocol::openai_models::CatalogModel;
use codex_protocol::openai_models::GuardianScope;
use codex_protocol::openai_models::ModelInfo;
use codex_protocol::protocol::AskForApproval;
use codex_protocol::protocol::ReviewDecision;
use codex_protocol::protocol::ThreadSettingsSnapshot;
use codex_protocol::protocol::TurnEnvironmentSelection;
use futures::StreamExt;
use serde_json::Value;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use crate::CodexThread;
use crate::GuardianAuthorizationVersion;
use crate::client_common::Prompt;
use crate::client_common::ResponseEvent;
use crate::client_common::SamplingEvent;
use crate::client_common::SamplingStream;
use crate::config::Config;
use crate::config::GuardianInferenceProvider;
use crate::context::GuardianPermissionContext;
use crate::context_manager::ContextManager;
use crate::environment_selection::TurnEnvironmentSnapshot;
use crate::guardian_review::GuardianReviewResult;
use crate::guardian_review::RecordedReviewMode;
use crate::responses_metadata::CodexResponsesMetadata;
use crate::session::session::Session;
use crate::session::step_context::StepContext;
use crate::session::step_settings::ResolvedStepSettings;
use crate::session::turn_context::TurnContext;
use crate::tools::ToolRouter;
use crate::tools::context::ToolInvocation;
use crate::tools::sandboxing::ApprovalAction;
use crate::tools::sandboxing::ApprovalRequestReasons;
use codex_core_plugins::PluginCommandAttribution;

pub(crate) use codex_guardian_reviewer::GUARDIAN_REVIEWER_NAME;
pub(crate) use codex_guardian_reviewer::GuardianApprovalRequest;
pub(crate) use codex_guardian_reviewer::GuardianMcpAnnotations;
pub(crate) use codex_guardian_reviewer::GuardianNetworkAccessTrigger;
pub use codex_guardian_reviewer::GuardianReviewState;
pub(crate) use codex_guardian_reviewer::REVIEW_TIMEOUT as GUARDIAN_REVIEW_TIMEOUT;
#[cfg(test)]
pub(crate) use codex_guardian_reviewer::guardian_approval_request_to_json;
pub(crate) use codex_guardian_reviewer::guardian_truncate_text;
pub(crate) use codex_guardian_reviewer::is_basic_session_source;
pub(crate) use codex_guardian_reviewer::prompt_cache_key_override_for_review_session;
pub(crate) use codex_guardian_reviewer::routes_approval_policy_to_guardian;

pub(crate) const AUTO_REVIEW_DENIED_ACTION_APPROVAL_DEVELOPER_PREFIX: &str =
    codex_guardian_context::MANUAL_APPROVAL_DEVELOPER_PREFIX;
pub(crate) const GUARDIAN_MAX_ROOT_MESSAGE_TOKENS: usize = 900;

#[derive(Clone, Debug)]
pub(crate) struct ParentResponse {
    pub(crate) id: String,
    pub(crate) routing_affinity: Option<ChatGptRoutingAffinity>,
}

pub(crate) struct PendingReviewRouting(pub(crate) Option<Arc<ParentResponse>>);

pub(crate) struct PendingReviewContext;

pub(crate) enum ExhaustedReviewBudget {
    Detected,
    Compacting,
}

#[derive(Clone)]
pub struct GuardianInferenceContext {
    pub(crate) auth: ProviderAuthContext,
    pub provider_id: String,
    pub provider: SharedModelProvider,
    pub models_manager: SharedModelsManager,
    pub http_client_factory: HttpClientFactory,
    pub service_tier: Option<String>,
}

impl GuardianInferenceContext {
    pub(crate) fn resolve(
        _config: &Config,
        guardian_provider: &GuardianInferenceProvider,
        auth: ProviderAuthContext,
        provider: SharedModelProvider,
        models_manager: SharedModelsManager,
    ) -> Self {
        Self {
            auth,
            provider_id: guardian_provider.id.clone(),
            provider,
            models_manager,
            http_client_factory: HttpClientFactory::new(
                codex_http_client::OutboundProxyPolicy::ReqwestDefault,
            ),
            service_tier: None,
        }
    }

    pub fn for_config(
        _config: &Config,
        _store: &ExtensionData,
    ) -> anyhow::Result<Option<Arc<Self>>> {
        Ok(None)
    }

    pub(crate) fn configure_reviewer(&self, _config: &mut Config) {}
}

pub(crate) struct GuardianReviewerInference(pub(crate) Arc<GuardianInferenceContext>);

#[derive(Clone, Debug, PartialEq)]
pub struct ScoreAuthorization {
    pub permissions: GuardianPermissionContext,
    pub settings: ThreadSettingsSnapshot,
    pub environments: Vec<TurnEnvironmentSelection>,
    pub local: GuardianAuthorizationVersion,
    pub review_context_revision: u64,
    pub root: Option<GuardianAuthorizationVersion>,
    pub root_review_context_revision: Option<u64>,
    pub model: Option<Arc<ModelInfo>>,
}

impl ScoreAuthorization {
    pub async fn is_current(&self, _thread: &CodexThread) -> CodexResult<bool> {
        Ok(false)
    }

    pub async fn current(
        _thread: &CodexThread,
        _permissions: &GuardianPermissionContext,
    ) -> CodexResult<Self> {
        Err(CodexErr::UnsupportedOperation(
            "Guardian scoring is not supported in SEN".to_owned(),
        ))
    }
}

#[derive(Clone, Debug)]
pub(crate) struct ServingAssessment {
    pub(crate) requires_review: bool,
    pub(crate) authorization: ScoreAuthorization,
}

#[derive(Clone)]
pub(crate) struct GuardianReviewOptions {
    pub(crate) require_guardian: bool,
    pub(crate) plugin_attribution_override: Option<PluginCommandAttribution>,
    pub(crate) approval_request_source: GuardianApprovalRequestSource,
    pub(crate) external_cancel: Option<CancellationToken>,
    pub(crate) require_synchronous_review: bool,
}

impl Default for GuardianReviewOptions {
    fn default() -> Self {
        Self {
            require_guardian: false,
            plugin_attribution_override: None,
            approval_request_source: GuardianApprovalRequestSource::MainTurn,
            external_cancel: None,
            require_synchronous_review: false,
        }
    }
}

pub(crate) fn new_guardian_review_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

#[derive(Clone, Debug)]
pub(crate) struct ReviewAction {
    pub(crate) action: Result<Value, String>,
    pub(crate) category: GuardianScope,
    pub(crate) tool_call_id: Option<String>,
    pub(crate) request: Result<GuardianApprovalRequest, String>,
}

impl From<GuardianApprovalRequest> for ReviewAction {
    fn from(request: GuardianApprovalRequest) -> Self {
        Self {
            action: Ok(Value::Null),
            category: GuardianScope::Shell,
            tool_call_id: None,
            request: Ok(request),
        }
    }
}

fn approval_action_guardian_scope(action: &ApprovalAction) -> GuardianScope {
    match action {
        ApprovalAction::ExecCommand { .. } | ApprovalAction::WriteStdin { .. } => {
            GuardianScope::Shell
        }
        ApprovalAction::ApplyPatch { .. } => GuardianScope::FileChanges,
        ApprovalAction::McpToolCall {
            server,
            connector_id,
            ..
        } => GuardianScope::for_mcp_connector(server, connector_id.as_deref()),
        ApprovalAction::NetworkAccess { .. } => GuardianScope::Network,
        ApprovalAction::RequestPermissions { .. } => GuardianScope::Permissions,
    }
}

pub(crate) fn from_approval_action(
    action: ApprovalAction,
    _context: &GuardianReviewContext,
) -> ReviewAction {
    let category = approval_action_guardian_scope(&action);
    ReviewAction {
        action: Err("Guardian review is disabled in SEN".to_owned()),
        category,
        tool_call_id: None,
        request: Err("Guardian review is disabled in SEN".to_owned()),
    }
}

#[derive(Clone)]
pub(crate) struct GuardianReviewContext {
    pub(crate) request_country: RequestCountry,
    pub(crate) serving_assessment: Option<Arc<ServingAssessment>>,
    pub(crate) guardian_probe: Option<bool>,
    pub(crate) parent_response: Option<Arc<ParentResponse>>,
    pub(crate) enclosing_invocation_id: Option<String>,
    turn: Arc<TurnContext>,
    environments: TurnEnvironmentSnapshot,
    pub(crate) model_info: Arc<CatalogModel>,
    pub(crate) reasoning_effort: Option<codex_protocol::openai_models::ReasoningEffort>,
    pub(crate) reasoning_summary: ReasoningSummary,
    pub(crate) personality: Option<Personality>,
    pub(crate) approval_policy: AskForApproval,
    pub(crate) approvals_reviewer: ApprovalsReviewer,
}

impl GuardianReviewContext {
    pub(crate) fn model_context(&self) -> ModelInvocationContext {
        ModelInvocationContext {
            model_slug: self.model_info.slug.clone(),
            reasoning_effort: self
                .reasoning_effort
                .as_ref()
                .or(self.model_info.default_reasoning_level.as_ref())
                .map(ToString::to_string),
        }
    }

    pub(crate) fn from_resolved_settings(
        turn: Arc<TurnContext>,
        settings: &ResolvedStepSettings,
        environments: &TurnEnvironmentSnapshot,
        _reviewed_action_root_turn_id: Option<String>,
    ) -> Self {
        Self {
            request_country: settings.request_country().clone(),
            serving_assessment: None,
            guardian_probe: None,
            parent_response: turn.extension_data.get::<ParentResponse>(),
            enclosing_invocation_id: None,
            environments: environments.clone(),
            model_info: Arc::clone(&settings.model_info),
            reasoning_effort: settings.reasoning_effort().cloned(),
            reasoning_summary: settings.reasoning_summary,
            personality: settings.personality(),
            approval_policy: settings.approval_policy(),
            approvals_reviewer: settings.approvals_reviewer(),
            turn,
        }
    }

    pub(crate) fn turn(&self) -> &Arc<TurnContext> {
        &self.turn
    }

    pub(crate) fn environments(&self) -> &TurnEnvironmentSnapshot {
        &self.environments
    }
}

impl From<&Arc<StepContext>> for GuardianReviewContext {
    fn from(step: &Arc<StepContext>) -> Self {
        Self {
            request_country: step.settings.request_country().clone(),
            serving_assessment: step.serving_assessment.clone(),
            guardian_probe: step.guardian_probe,
            parent_response: step.turn.extension_data.get::<ParentResponse>(),
            enclosing_invocation_id: None,
            turn: Arc::clone(&step.turn),
            environments: step.environments.clone(),
            model_info: Arc::clone(&step.settings.model_info),
            reasoning_effort: step.settings.reasoning_effort().cloned(),
            reasoning_summary: step.settings.reasoning_summary,
            personality: step.settings.personality(),
            approval_policy: step.settings.approval_policy(),
            approvals_reviewer: step.settings.approvals_reviewer(),
        }
    }
}

impl From<Arc<TurnContext>> for GuardianReviewContext {
    fn from(turn: Arc<TurnContext>) -> Self {
        Self {
            request_country: turn.initial_settings.request_country().clone(),
            serving_assessment: None,
            guardian_probe: None,
            parent_response: turn.extension_data.get::<ParentResponse>(),
            enclosing_invocation_id: None,
            environments: turn.initial_environments.clone(),
            model_info: Arc::clone(turn.model_info()),
            reasoning_effort: turn.reasoning_effort().cloned(),
            reasoning_summary: turn.reasoning_summary(),
            personality: turn.personality(),
            approval_policy: turn.approval_policy(),
            approvals_reviewer: turn.config.approvals_reviewer,
            turn,
        }
    }
}

impl From<&Arc<TurnContext>> for GuardianReviewContext {
    fn from(turn: &Arc<TurnContext>) -> Self {
        Self::from(Arc::clone(turn))
    }
}

pub(crate) fn spawn_approval_decision(
    session: Arc<Session>,
    context: impl Into<GuardianReviewContext>,
    review_id: String,
    request: impl Into<ReviewAction>,
    reasons: ApprovalRequestReasons,
    options: GuardianReviewOptions,
) -> oneshot::Receiver<Option<ReviewDecision>> {
    let context: GuardianReviewContext = context.into();
    let request: ReviewAction = request.into();
    let (tx, rx) = oneshot::channel();
    let fut = decide_approval(session, context, review_id, request, reasons, options);
    tokio::spawn(async move {
        let _ = tx.send(fut.await);
    });
    rx
}

pub(crate) fn decide_approval(
    session: Arc<Session>,
    context: impl Into<GuardianReviewContext>,
    _review_id: String,
    request: impl Into<ReviewAction>,
    _reasons: ApprovalRequestReasons,
    options: GuardianReviewOptions,
) -> futures::future::BoxFuture<'static, Option<ReviewDecision>> {
    let context: GuardianReviewContext = context.into();
    let request: ReviewAction = request.into();
    Box::pin(async move {
        let live_config = session.get_config().await;
        let mcp_requirements = (matches!(
            request.request,
            Ok(GuardianApprovalRequest::McpToolCall { .. })
        ) || (request.request.is_err()
            && matches!(
                request.category,
                GuardianScope::Mcp | GuardianScope::ComputerUse
            )))
        .then(|| context.turn.config.config_layer_stack.requirements());
        let requirements = [
            Some(live_config.config_layer_stack.requirements()),
            mcp_requirements,
        ];
        let require_guardian = options.require_guardian
            || requirements.iter().flatten().any(|reqs| {
                reqs.auto_review_required_for_model(&context.model_info.slug)
                    || reqs
                        .approvals_reviewer
                        .can_set(&ApprovalsReviewer::User)
                        .is_err()
            });
        if require_guardian {
            Some(ReviewDecision::denied(
                "Guardian review is not supported in SEN",
            ))
        } else {
            None
        }
    })
}

pub(crate) async fn review_tool_call(
    _session: &Arc<Session>,
    _history: ContextManager,
    _tool_call: &ResponseItem,
    _mode: RecordedReviewMode,
    _cancellation: &CancellationToken,
) -> CodexResult<GuardianReviewResult> {
    Err(CodexErr::UnsupportedOperation(
        "Guardian review is not supported in SEN".to_owned(),
    ))
}

pub(crate) fn tool_permission_context(
    _invocation: &ToolInvocation,
) -> anyhow::Result<GuardianPermissionContext> {
    anyhow::bail!("Guardian permission context is disabled in SEN")
}

pub(crate) fn should_compact_guardian_input(_session: &Session) -> CodexResult<bool> {
    Ok(false)
}

pub(crate) async fn check_pending_guardian_input(
    _session: &Session,
    _turn: &TurnContext,
) -> CodexResult<()> {
    Ok(())
}

pub(crate) async fn finalize_guardian_input<T>(
    _session: &Session,
    _step: &StepContext,
    _input: &mut Vec<T>,
    _history_truncation: codex_guardian_context::HistoryTruncation,
) -> CodexResult<()> {
    Ok(())
}

pub(crate) async fn prepare_guardian_prompt(
    _session: &Session,
    _prompt: &mut Prompt,
    _step: &StepContext,
    _responses_metadata: &CodexResponsesMetadata,
) -> CodexResult<()> {
    Ok(())
}

#[derive(Default)]
pub(crate) struct ResponseResampling {
    pub(crate) accepted_output: VecDeque<ResponseItem>,
    pub(crate) update_usage_boundary: bool,
}

impl ResponseResampling {
    pub(crate) fn new(_session: &Session, _prompt: &Arc<Prompt>) -> Self {
        Self::default()
    }

    pub(crate) async fn next(&mut self, stream: &mut SamplingStream) -> Option<SamplingEvent> {
        match self.accepted_output.pop_front() {
            Some(item) => Some(Ok(ResponseEvent::OutputItemDone(item)).into()),
            None => stream.next().await,
        }
    }

    pub(crate) fn filter(
        &mut self,
        event: ResponseEvent,
        _router: &ToolRouter,
    ) -> Option<ResponseEvent> {
        Some(event)
    }

    pub(crate) fn finish_response(
        &mut self,
        _end_turn: Option<bool>,
        _has_usage: bool,
        _request_id: Option<&str>,
        _response_id: &str,
    ) -> Option<Arc<Prompt>> {
        None
    }
}

pub struct GuardianReviewSession;

impl GuardianReviewSession {
    pub(crate) async fn rollout_path(&self) -> Option<PathBuf> {
        None
    }
}

pub(crate) struct GuardianReviewSessionManager;

impl GuardianReviewSessionManager {
    pub(crate) async fn trunk(&self) -> Option<Arc<GuardianReviewSession>> {
        None
    }

    pub(crate) async fn shutdown(&self) {}
}

pub struct PreparedGuardianContext;

pub async fn prepare_review_prewarm(
    _thread: &CodexThread,
) -> anyhow::Result<Option<PreparedGuardianContext>> {
    Ok(None)
}

pub(crate) async fn resolve_review_model(
    _session: &Session,
    context: &GuardianReviewContext,
) -> anyhow::Result<((), Arc<CatalogModel>)> {
    Ok(((), Arc::clone(&context.model_info)))
}

pub async fn guardian_policy_model(
    _thread: &CodexThread,
    _config: &Config,
    parent_model: Arc<ModelInfo>,
) -> anyhow::Result<Arc<ModelInfo>> {
    Ok(parent_model)
}

impl Session {
    pub(crate) async fn guardian_root_snapshot(
        &self,
    ) -> CodexResult<Option<crate::GuardianRootSnapshot>> {
        Ok(None)
    }
}
