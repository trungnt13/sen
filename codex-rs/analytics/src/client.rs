use std::sync::Arc;
use std::time::Duration;

use crate::event_transport::AnalyticsEventTransport;
use crate::events::AppServerRpcTransport;
use crate::events::GuardianReviewAnalyticsResult;
use crate::events::GuardianReviewTrackContext;
use crate::facts::AnalyticsJsonRpcError;
use crate::facts::AppInvocation;
use crate::facts::ArtifactOperation;
use crate::facts::CodeModeToolCallFact;
use crate::facts::CodexCompactionEvent;
use crate::facts::CodexGoalEvent;
use crate::facts::ControlToolCallFact;
use crate::facts::ElicitationType;
use crate::facts::HookRunFact;
use crate::facts::ImagePreparationFact;
use crate::facts::McpToolCallElicitation;
use crate::facts::PluginEventMetadata;
use crate::facts::PluginInstallRequested;
use crate::facts::PluginInstallSource;
use crate::facts::PluginMeasurementsInput;
use crate::facts::SkillInvocation;
use crate::facts::SubAgentThreadStartedInput;
use crate::facts::TrackEventsContext;
use crate::facts::TurnCodexErrorFact;
use crate::facts::TurnProfileFact;
use crate::facts::TurnResolvedConfigFact;
use crate::facts::TurnTokenUsageFact;
use crate::guardian_v2::GuardianV2Event;
use crate::mcp_runtime_refresh::McpRuntimeRefreshEvent;
use crate::product_attribution::ThreadProductUpdate;
use crate::thread_hint::ThreadHintStatusEvent;
use codex_app_server_protocol::ClientRequest;
use codex_app_server_protocol::ClientResponsePayload;
use codex_app_server_protocol::InitializeParams;
use codex_app_server_protocol::JSONRPCErrorError;
use codex_app_server_protocol::RequestId;
use codex_app_server_protocol::ServerNotification;
use codex_app_server_protocol::ServerRequest;
use codex_app_server_protocol::ServerResponse;
use codex_features::RuntimeAuthMode;
use codex_login::AuthManager;
use codex_model_provider::ChatgptBaseUrl;
use codex_plugin::PluginTelemetryMetadata;
use codex_protocol::ThreadId;
use codex_protocol::items::CollabAgentToolCallItem;
use codex_protocol::protocol::Event;
use codex_protocol::request_permissions::RequestPermissionsResponse;
use codex_runtime_agent_instance::RuntimeAuthSlot;
use http::HeaderMap;

#[derive(Clone, Debug)]
pub struct AnalyticsEventsClient {
    consent_enabled: bool,
}

impl AnalyticsEventsClient {
    pub fn new(
        _auth_manager: Arc<AuthManager>,
        _base_url: impl Into<ChatgptBaseUrl>,
        analytics_enabled: Option<bool>,
    ) -> Self {
        Self {
            consent_enabled: analytics_enabled != Some(false),
        }
    }

    pub fn new_with_event_transport(
        _auth_manager: Arc<AuthManager>,
        _base_url: impl Into<ChatgptBaseUrl>,
        analytics_enabled: Option<bool>,
        _event_transport: Arc<dyn AnalyticsEventTransport>,
    ) -> Self {
        Self {
            consent_enabled: analytics_enabled != Some(false),
        }
    }

    pub fn new_with_runtime(
        _auth_manager: Arc<AuthManager>,
        _base_url: impl Into<ChatgptBaseUrl>,
        analytics_enabled: Option<bool>,
        _runtime_auth: Option<(RuntimeAuthSlot, RuntimeAuthMode)>,
        _api_key_headers: HeaderMap,
    ) -> Self {
        Self {
            consent_enabled: analytics_enabled != Some(false),
        }
    }

    pub fn for_auth_context(
        &self,
        _auth_manager: Arc<AuthManager>,
        _base_url: String,
        _runtime_auth: Option<(RuntimeAuthSlot, RuntimeAuthMode)>,
        _api_key_headers: HeaderMap,
    ) -> Self {
        self.clone()
    }

    pub fn disabled() -> Self {
        Self {
            consent_enabled: false,
        }
    }

    pub async fn flush(&self) {}

    pub fn consent_enabled(&self) -> bool {
        self.consent_enabled
    }

    pub fn has_event_destination(&self) -> bool {
        false
    }

    pub fn update_thread_product_sku(&self, _thread_id: ThreadId, _update: ThreadProductUpdate) {}

    pub fn track_plugin_measurements(&self, _input: PluginMeasurementsInput) {}

    pub fn track_skill_invocations(
        &self,
        _tracking: TrackEventsContext,
        _invocations: Vec<SkillInvocation>,
    ) {
    }

    pub fn track_artifact_operation(
        &self,
        _tracking: TrackEventsContext,
        _operation: ArtifactOperation,
    ) {
    }

    pub fn track_initialize(
        &self,
        _connection_id: u64,
        _params: InitializeParams,
        _product_client_id: String,
        _rpc_transport: AppServerRpcTransport,
    ) {
    }

    pub fn track_subagent_thread_started(&self, _input: SubAgentThreadStartedInput) {}

    pub fn track_guardian_session_event(&self, _thread_id: ThreadId, _event: &Event) {}

    pub fn track_collab_tool_call(
        &self,
        _turn_id: String,
        _item: CollabAgentToolCallItem,
        _started_at_ms: i64,
        _completed_at_ms: i64,
    ) {
    }

    pub fn track_code_mode_tool_call(&self, _input: CodeModeToolCallFact) {}

    pub fn track_control_tool_call(&self, _input: ControlToolCallFact) {}

    pub fn track_guardian_review(
        &self,
        _tracking: &GuardianReviewTrackContext,
        _result: GuardianReviewAnalyticsResult,
        _completed_at_ms: u64,
        _elapsed: Duration,
    ) {
    }

    pub fn track_app_mentioned(
        &self,
        _tracking: TrackEventsContext,
        _mentions: Vec<AppInvocation>,
    ) {
    }

    pub fn track_request(
        &self,
        _connection_id: u64,
        _request_id: RequestId,
        _request: &ClientRequest,
    ) {
    }

    pub fn track_app_used(
        &self,
        _tracking: TrackEventsContext,
        _app: AppInvocation,
        _elicitation_type: Option<ElicitationType>,
    ) {
    }

    pub fn track_mcp_tool_call_elicitation(&self, _input: McpToolCallElicitation) {}

    pub fn track_hook_run(&self, _tracking: TrackEventsContext, _hook: HookRunFact) {}

    pub fn track_plugin_used(
        &self,
        _tracking: TrackEventsContext,
        _plugin: PluginTelemetryMetadata,
    ) {
    }

    pub fn track_plugin_install_requested(
        &self,
        _tracking: TrackEventsContext,
        _request: PluginInstallRequested,
    ) {
    }

    pub fn track_compaction(&self, _event: CodexCompactionEvent) {}

    pub fn track_realtime_session_updated(&self, _thread_id: String, _realtime_session_id: String) {
    }

    pub fn track_guardian_v2_event(&self, _event: GuardianV2Event) {}

    pub fn track_goal_event(&self, _event: CodexGoalEvent) {}

    pub fn track_thread_hint_status(&self, _event: ThreadHintStatusEvent) {}

    pub fn track_mcp_runtime_refresh(&self, _event: McpRuntimeRefreshEvent) {}

    pub fn track_image_preparation(&self, _fact: ImagePreparationFact) {}

    pub fn track_turn_resolved_config(&self, _fact: TurnResolvedConfigFact) {}

    pub fn track_turn_token_usage(&self, _fact: TurnTokenUsageFact) {}

    pub fn track_turn_profile(&self, _fact: TurnProfileFact) {}

    pub fn track_turn_codex_error(&self, _fact: TurnCodexErrorFact) {}

    pub fn track_accepted_user_input(&self, _turn_id: &str, _used_dictation: Option<bool>) {}

    pub fn track_plugin_installed(&self, _plugin: PluginEventMetadata) {}

    pub fn track_plugin_install_failed(
        &self,
        _plugin: PluginEventMetadata,
        _source: PluginInstallSource,
        _error_type: String,
        _sub_error_type: Option<String>,
    ) {
    }

    pub fn track_plugin_uninstalled(&self, _plugin: PluginTelemetryMetadata) {}

    pub fn track_plugin_enabled(&self, _plugin: PluginTelemetryMetadata) {}

    pub fn track_plugin_disabled(&self, _plugin: PluginTelemetryMetadata) {}

    pub fn track_response(
        &self,
        _connection_id: u64,
        _request_id: RequestId,
        _response: &ClientResponsePayload,
    ) {
    }

    pub fn track_response_with_thread_originator(
        &self,
        _connection_id: u64,
        _request_id: RequestId,
        _response: &ClientResponsePayload,
        _thread_originator: String,
    ) {
    }

    pub fn track_error_response(
        &self,
        _connection_id: u64,
        _request_id: RequestId,
        _error: JSONRPCErrorError,
        _error_type: Option<AnalyticsJsonRpcError>,
    ) {
    }

    pub fn track_server_request(&self, _connection_id: u64, _request: ServerRequest) {}

    pub fn track_server_response(&self, _completed_at_ms: u64, _response: ServerResponse) {}

    pub fn track_effective_permissions_approval_response(
        &self,
        _completed_at_ms: u64,
        _request_id: RequestId,
        _response: RequestPermissionsResponse,
    ) {
    }

    pub fn track_server_request_aborted(&self, _completed_at_ms: u64, _request_id: RequestId) {}

    pub fn track_notification(&self, _notification: &ServerNotification) {}
}
