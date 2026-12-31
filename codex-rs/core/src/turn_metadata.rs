use std::collections::BTreeMap;
use std::collections::HashMap;
use std::sync::OnceLock;
use std::sync::RwLock;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;

use serde_json::Value;

use crate::responses_metadata::CodexResponsesMetadata;
use crate::responses_metadata::CodexResponsesRequestKind;
use crate::responses_metadata::filter_extra_metadata;
use crate::responses_metadata::subagent_header_value;
use crate::responses_metadata::subagent_metadata_kind;
use crate::sandbox_tags::SandboxTags;
use crate::session::step_settings::ResolvedStepSettings;
use codex_file_system::WindowsSandboxSelection;
use codex_protocol::AgentPath;
use codex_protocol::ThreadId;
use codex_protocol::models::PermissionProfile;
use codex_protocol::openai_models::ModelInfo;
use codex_protocol::openai_models::ReasoningEffort as ReasoningEffortConfig;
use codex_protocol::protocol::SessionSource;
use codex_protocol::protocol::ThreadSource;
use codex_protocol::turn_input::ResponsesApiClientMetadataUpdate;
use codex_utils_absolute_path::AbsolutePathBuf;

const USER_INPUT_REQUESTED_DURING_TURN_KEY: &str = "user_input_requested_during_turn";

fn is_targeted_continuation(value: &str) -> bool {
    serde_json::from_str::<Value>(value).is_ok_and(|value| value.get("review_target").is_some())
}

/// Captured execution settings for tools and hooks, not model requests.
#[derive(serde::Serialize)]
pub(crate) struct ExecutionMetadata<'a> {
    pub(crate) model: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) reasoning_effort: Option<ReasoningEffortConfig>,
    pub(crate) node_repl_disabled: bool,
    pub(crate) auto_review_enabled: bool,
    pub(crate) node_repl_auto_review_required: bool,
}

impl<'a> ExecutionMetadata<'a> {
    pub(crate) fn from_settings(settings: &'a ResolvedStepSettings) -> Self {
        Self {
            model: settings.model_info.slug.as_str(),
            reasoning_effort: settings.effective_reasoning_effort(),
            node_repl_disabled: settings.model_info.node_repl_disabled,
            auto_review_enabled: crate::guardian::routes_approval_policy_to_guardian(
                settings.approval_policy(),
                settings.approvals_reviewer(),
            ),
            node_repl_auto_review_required: settings.model_info.computer_use_review_required(),
        }
    }
}

#[derive(serde::Serialize)]
struct ToolMetadata<'a> {
    session_id: &'a str,
    thread_id: &'a str,
    turn_id: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    forked_from_thread_id: Option<ThreadId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    parent_thread_id: Option<ThreadId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    subagent_kind: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    thread_source: Option<&'a ThreadSource>,
    #[serde(skip_serializing_if = "Option::is_none")]
    turn_trigger: Option<&'a str>,
    #[serde(flatten)]
    sandbox: SandboxTags,
    #[serde(flatten)]
    execution: ExecutionMetadata<'a>,
    analytics_enabled: bool,
    codex_version: &'static str,
}

pub fn detached_memory_responses_metadata(
    session_id: String,
    thread_id: String,
    window_id: String,
    session_source: &SessionSource,
) -> CodexResponsesMetadata {
    CodexResponsesMetadata {
        turn_id: Some(uuid::Uuid::now_v7().to_string()),
        request_kind: Some(CodexResponsesRequestKind::Memory),
        subagent_header: subagent_header_value(session_source),
        ..CodexResponsesMetadata::new(session_id, thread_id, window_id)
    }
}

#[derive(Debug)]
pub(crate) struct TurnMetadataState {
    session_id: String,
    thread_id: String,
    forked_from_thread_id: Option<ThreadId>,
    parent_thread_id: Option<ThreadId>,
    parent_turn_id: OnceLock<String>,
    initiating_agent_path: OnceLock<AgentPath>,
    root_turn_id: OnceLock<String>,
    subagent_header: Option<String>,
    subagent_kind: Option<String>,
    thread_source: Option<ThreadSource>,
    turn_trigger: OnceLock<String>,
    turn_id: String,
    pub(crate) turn_model: String,
    // TODO(anp): Derive this cached tag from TurnEnvironment::sandbox_context
    // so metadata reflects the selected environment's backend.
    pub(crate) sandbox_tags: SandboxTags,
    responses_api_metadata: RwLock<BTreeMap<String, String>>,
    responsesapi_client_metadata: RwLock<BTreeMap<String, String>>,
    user_input_requested_during_turn: AtomicBool,
}

impl TurnMetadataState {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        session_id: String,
        thread_id: String,
        forked_from_thread_id: Option<ThreadId>,
        parent_thread_id: Option<ThreadId>,
        session_source: &SessionSource,
        thread_source: Option<ThreadSource>,
        turn_id: String,
        cwd: AbsolutePathBuf,
        permission_profile: &PermissionProfile,
        windows_sandbox_selection: impl Into<WindowsSandboxSelection>,
        enforce_managed_network: bool,
        model_info: &ModelInfo,
    ) -> Self {
        let sandbox_tags = SandboxTags::new(
            permission_profile,
            cwd.as_path(),
            windows_sandbox_selection.into(),
            enforce_managed_network,
        );
        Self {
            session_id,
            thread_id,
            forked_from_thread_id,
            parent_thread_id,
            parent_turn_id: OnceLock::new(),
            initiating_agent_path: OnceLock::new(),
            root_turn_id: OnceLock::new(),
            subagent_header: subagent_header_value(session_source),
            subagent_kind: subagent_metadata_kind(session_source),
            thread_source,
            turn_trigger: OnceLock::new(),
            turn_id,
            turn_model: model_info.slug.clone(),
            sandbox_tags,
            responses_api_metadata: RwLock::new(BTreeMap::new()),
            responsesapi_client_metadata: RwLock::new(BTreeMap::new()),
            user_input_requested_during_turn: AtomicBool::new(false),
        }
    }

    pub(crate) fn current_meta_value_for_mcp_request(
        &self,
        execution: ExecutionMetadata<'_>,
    ) -> Option<serde_json::Value> {
        let mut extra = self.client_metadata();
        for key in self
            .responses_api_metadata
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .keys()
        {
            extra.remove(key);
        }
        self.current_meta_value_for_tool_request(extra, self.forked_from_thread_id, execution)
    }

    pub(crate) fn current_meta_value_for_extension_request(
        &self,
        execution: ExecutionMetadata<'_>,
    ) -> Option<Value> {
        // Native extensions also receive configured metadata, unlike external MCP servers.
        self.current_meta_value_for_tool_request(
            self.request_metadata(),
            self.forked_from_thread_id
                .filter(|_| self.parent_thread_id.is_none()),
            execution,
        )
    }

    fn current_meta_value_for_tool_request(
        &self,
        mut extra: BTreeMap<String, String>,
        forked_from_thread_id: Option<ThreadId>,
        execution: ExecutionMetadata<'_>,
    ) -> Option<Value> {
        // A review target is for Responses admission, not external tools or hooks.
        if extra
            .get("misalignment_override")
            .is_some_and(|value| is_targeted_continuation(value))
        {
            extra.remove("misalignment_override");
        }
        let Value::Object(mut metadata) = serde_json::to_value(ToolMetadata {
            session_id: &self.session_id,
            thread_id: &self.thread_id,
            turn_id: &self.turn_id,
            forked_from_thread_id,
            parent_thread_id: self.parent_thread_id,
            subagent_kind: self.subagent_kind.as_deref(),
            thread_source: self.thread_source.as_ref(),
            turn_trigger: self.turn_trigger.get().map(String::as_str),
            sandbox: self.sandbox_tags,
            execution,
            analytics_enabled: false,
            codex_version: env!("CARGO_PKG_VERSION"),
        })
        .ok()?
        else {
            return None;
        };
        for (key, value) in extra {
            metadata.entry(key).or_insert(Value::String(value));
        }
        if self
            .user_input_requested_during_turn
            .load(Ordering::Relaxed)
        {
            metadata.insert(
                USER_INPUT_REQUESTED_DURING_TURN_KEY.to_string(),
                Value::Bool(true),
            );
        }
        Some(Value::Object(metadata))
    }

    pub(crate) fn to_responses_metadata(
        &self,
        window_id: String,
        request_kind: CodexResponsesRequestKind,
    ) -> CodexResponsesMetadata {
        let mut extra = self.request_metadata();
        if matches!(request_kind, CodexResponsesRequestKind::Compaction)
            && extra
                .get("misalignment_override")
                .is_some_and(|value| is_targeted_continuation(value))
        {
            // Reviewed intent belongs to the pending turn, not pre-turn compaction.
            extra.remove("misalignment_override");
        }
        let parent_response_id =
            if self.subagent_header.as_deref() == Some(crate::guardian::GUARDIAN_REVIEWER_NAME) {
                extra.remove("parent_response_id")
            } else {
                None
            };
        CodexResponsesMetadata {
            parent_response_id,
            turn_id: Some(self.turn_id.clone()),
            request_kind: Some(request_kind),
            parent_thread_id: self.parent_thread_id,
            subagent_header: self.subagent_header.clone(),
            extra,
            ..CodexResponsesMetadata::new(
                self.session_id.clone(),
                self.thread_id.clone(),
                window_id,
            )
        }
    }

    pub(crate) fn mark_user_input_requested_during_turn(&self) {
        self.user_input_requested_during_turn
            .store(true, Ordering::Relaxed);
    }

    pub(crate) fn set_parent_turn_id(&self, parent_turn_id: String) {
        if parent_turn_id.trim().is_empty() {
            return;
        }
        let _ = self.parent_turn_id.set(parent_turn_id);
    }

    pub(crate) fn parent_turn_id(&self) -> Option<String> {
        self.parent_turn_id.get().cloned()
    }

    pub(crate) fn set_initiating_agent_path(&self, initiating_agent_path: AgentPath) {
        let _ = self.initiating_agent_path.set(initiating_agent_path);
    }

    pub(crate) fn initiating_agent_path(&self) -> Option<&AgentPath> {
        self.initiating_agent_path.get()
    }

    pub(crate) fn set_root_turn_id(&self, root_turn_id: String) {
        if root_turn_id.trim().is_empty() {
            return;
        }
        let _ = self.root_turn_id.set(root_turn_id);
    }

    pub(crate) fn set_turn_trigger(&self, turn_trigger: String) {
        if turn_trigger.trim().is_empty() {
            return;
        }
        let _ = self.turn_trigger.set(turn_trigger);
    }

    pub(crate) fn current_turn_trigger(&self) -> Option<String> {
        self.turn_trigger.get().cloned()
    }

    pub(crate) fn root_turn_id(&self) -> Option<String> {
        self.root_turn_id.get().cloned()
    }

    pub(crate) fn apply_start_responsesapi_client_metadata(
        &self,
        update: ResponsesApiClientMetadataUpdate,
    ) {
        self.update_responsesapi_client_metadata(update);
    }

    /// Capture client attribution without carrying the parent's review or routing intent.
    pub(crate) fn client_metadata_for_child(&self) -> HashMap<String, String> {
        self.responsesapi_client_metadata
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .filter(|(key, _)| {
                !matches!(
                    key.as_str(),
                    "misalignment_override" | "parent_response_id" | "mcp_request_meta"
                )
            })
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect()
    }

    pub(crate) fn update_responsesapi_client_metadata(
        &self,
        update: ResponsesApiClientMetadataUpdate,
    ) {
        let replacement = update.replacement.map(filter_extra_metadata);
        let patch = update.patch.map(filter_extra_metadata).unwrap_or_default();
        if replacement.is_none() && patch.is_empty() {
            return;
        }
        let mut current = self
            .responsesapi_client_metadata
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let continuation = current
            .get("misalignment_override")
            .filter(|value| is_targeted_continuation(value))
            .cloned();
        if let Some(replacement) = replacement {
            *current = replacement;
        }
        current.extend(patch);
        if let Some(continuation) = continuation {
            // Steering may update other metadata, but cannot replace the reviewed block.
            current.insert("misalignment_override".to_string(), continuation);
        }
    }

    pub(crate) fn set_responses_api_metadata(
        &self,
        responses_api_metadata: BTreeMap<String, String>,
    ) {
        let mut metadata = filter_extra_metadata(responses_api_metadata);
        // Only explicit per-turn metadata can acknowledge a reviewed block.
        metadata.remove("misalignment_override");
        *self
            .responses_api_metadata
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = metadata;
    }

    fn client_metadata(&self) -> BTreeMap<String, String> {
        self.responsesapi_client_metadata
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn request_metadata(&self) -> BTreeMap<String, String> {
        let mut extra = self.client_metadata();
        extra.extend(
            self.responses_api_metadata
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone(),
        );
        extra
    }
}
#[cfg(test)]
#[path = "turn_metadata_tests.rs"]
mod tests;
