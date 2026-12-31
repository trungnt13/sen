use super::*;

use crate::responses_metadata::ANALYTICS_ENABLED_KEY;
use crate::responses_metadata::AUTO_REVIEW_ENABLED_KEY;
use crate::responses_metadata::CONTEXT_WINDOW_ID_KEY;
use crate::responses_metadata::CodexResponsesMetadata;
use crate::responses_metadata::CodexResponsesRequestKind;
use crate::responses_metadata::CompactionTurnMetadata;
use crate::responses_metadata::FORKED_FROM_ORDINAL_EXCLUSIVE_KEY;
use crate::responses_metadata::INSTALLATION_ID_KEY;
use crate::responses_metadata::LEGACY_CODE_MODE_TOOL_NAMES_KEY;
use crate::responses_metadata::NODE_REPL_AUTO_REVIEW_REQUIRED_KEY;
use crate::responses_metadata::NODE_REPL_DISABLED_KEY;
use crate::responses_metadata::PARENT_TURN_ID_KEY;
use crate::responses_metadata::ROOT_TURN_ID_KEY;
use crate::responses_metadata::SANDBOX_MODE_KEY;
use crate::responses_metadata::TOOL_NAMESPACES_INFO_KEY;
use crate::responses_metadata::TURN_TRIGGER_KEY;
use crate::responses_metadata::WINDOW_ID_KEY;
use crate::responses_metadata::WINDOW_NUMBER_KEY;
use crate::responses_metadata::validate_extra_metadata;
use crate::session::step_context::StepContext;
use crate::session::tests::make_session_and_context;
use crate::session::tests::update_turn_settings_for_test;
use codex_analytics::CompactionImplementation;
use codex_analytics::CompactionPhase;
use codex_analytics::CompactionReason;
use codex_analytics::CompactionTrigger;
use codex_models_manager::model_info::model_info_from_slug;
use codex_protocol::AgentPath;
use codex_protocol::config_types::WindowsSandboxLevel;
use codex_protocol::models::PermissionProfile;
use codex_protocol::openai_models::ReasoningEffort as ReasoningEffortConfig;
use codex_protocol::protocol::SessionSource;
use codex_protocol::protocol::SubAgentSource;
use codex_protocol::protocol::ThreadSource;
use codex_sandboxing::SandboxType;
use codex_sandboxing::get_platform_sandbox;
use core_test_support::PathExt;
use pretty_assertions::assert_eq;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Arc;
use tempfile::TempDir;

fn test_mcp_turn_metadata_context() -> ExecutionMetadata<'static> {
    ExecutionMetadata {
        model: "gpt-5.4",
        reasoning_effort: Some(ReasoningEffortConfig::High),
        node_repl_disabled: false,
        auto_review_enabled: true,
        node_repl_auto_review_required: true,
    }
}

fn test_turn_responses_metadata(
    state: &TurnMetadataState,
    window_id: &str,
) -> CodexResponsesMetadata {
    state.to_responses_metadata(window_id.to_string(), CodexResponsesRequestKind::Turn)
}

fn test_turn_responses_metadata_json(state: &TurnMetadataState, window_id: &str) -> String {
    test_turn_responses_metadata(state, window_id)
        .turn_metadata_json()
        .expect("turn metadata json")
}

fn test_compaction_responses_metadata_json(
    state: &TurnMetadataState,
    window_id: &str,
    compaction: CompactionTurnMetadata,
) -> String {
    state
        .to_responses_metadata(
            window_id.to_string(),
            CodexResponsesRequestKind::Compaction(compaction),
        )
        .turn_metadata_json()
        .expect("turn metadata json")
}

fn test_turn_metadata_header(state: &TurnMetadataState) -> String {
    state
        .responses_metadata_template()
        .turn_metadata_json()
        .expect("header")
}

#[test]
fn detached_memory_responses_metadata_starts_an_independent_root_turn() {
    let temp_dir = TempDir::new().expect("temp dir");
    let cwd = temp_dir.path().abs();

    let metadata = detached_memory_responses_metadata(
        String::new(),
        String::new(),
        String::new(),
        &SessionSource::Unknown,
        &cwd,
        &PermissionProfile::read_only(),
        Some("none"),
    );
    let header = metadata.turn_metadata_json().expect("header");
    assert!(header.is_ascii());
    assert!(!header.contains("東京"));
    let parsed: Value = serde_json::from_str(&header).expect("valid json");
    assert_eq!(parsed["request_kind"].as_str(), Some("memory"));
    assert_eq!(
        parsed["thread_source"].as_str(),
        Some("memory_consolidation")
    );
    assert_eq!(parsed[SANDBOX_MODE_KEY].as_str(), Some("read-only"));
    assert!(parsed.get("session_id").is_none());
    assert!(parsed.get("thread_id").is_none());
    assert!(parsed.get("forked_from_thread_id").is_none());
    let turn_id = parsed["turn_id"].as_str().expect("memory turn ID");
    uuid::Uuid::parse_str(turn_id).expect("memory turn ID is a UUID");
    assert_eq!(parsed[ROOT_TURN_ID_KEY], parsed["turn_id"]);
    let client_metadata = metadata.client_metadata("test");
    assert_eq!(
        client_metadata.get("turn_id").map(String::as_str),
        Some(turn_id)
    );
    assert_eq!(
        client_metadata.get(ROOT_TURN_ID_KEY).map(String::as_str),
        Some(turn_id)
    );
    assert!(parsed.get(WINDOW_ID_KEY).is_none());
}

#[test]
fn detached_memory_responses_metadata_omits_empty_workspace_metadata() {
    let temp_dir = TempDir::new().expect("temp dir");
    let cwd = temp_dir.path().abs();

    let header = detached_memory_responses_metadata(
        String::new(),
        String::new(),
        String::new(),
        &SessionSource::Unknown,
        &cwd,
        &PermissionProfile::read_only(),
        /*sandbox*/ None,
    )
    .turn_metadata_json()
    .expect("detached memory should emit its request kind");
    let parsed: Value = serde_json::from_str(&header).expect("valid json");
    let turn_id = parsed["turn_id"].as_str().expect("memory turn ID");
    uuid::Uuid::parse_str(turn_id).expect("memory turn ID is a UUID");

    assert_eq!(
        parsed,
        serde_json::json!({
            "turn_id": turn_id,
            "root_turn_id": turn_id,
            "request_kind": "memory",
            "sandbox_mode": "read-only",
            "thread_source": "memory_consolidation",
            "turn_trigger": "memory_consolidation",
            "analytics_enabled": false,
        })
    );
}

#[test]
fn turn_metadata_state_includes_sandbox_metadata() {
    let temp_dir = TempDir::new().expect("temp dir");
    let cwd = temp_dir.path().abs();
    let permission_profile = PermissionProfile::read_only();

    let state = TurnMetadataState::new(
        "session-a".to_string(),
        "thread-a".to_string(),
        /*forked_from_thread_id*/ None,
        /*parent_thread_id*/ None,
        &SessionSource::Exec,
        /*thread_source*/ None,
        "turn-a".to_string(),
        cwd,
        &permission_profile,
        WindowsSandboxLevel::Disabled,
        /*enforce_managed_network*/ false,
        /*auto_review_enabled*/ true,
        &model_info_from_slug("gpt-5.4"),
    );

    let header = test_turn_metadata_header(&state);
    let json: Value = serde_json::from_str(&header).expect("json");
    let sandbox_name = json.get("sandbox").and_then(Value::as_str);
    let sandbox_mode = json.get(SANDBOX_MODE_KEY).and_then(Value::as_str);
    let auto_review_enabled = json.get(AUTO_REVIEW_ENABLED_KEY).and_then(Value::as_bool);
    let session_id = json.get("session_id").and_then(Value::as_str);
    let thread_id = json.get("thread_id").and_then(Value::as_str);

    assert!(json.get("request_kind").is_none());
    let expected_sandbox = get_platform_sandbox(/*windows_sandbox_enabled*/ false)
        .map(SandboxType::as_metric_tag)
        .unwrap_or("none");
    assert_eq!(sandbox_name, Some(expected_sandbox));
    assert_eq!(sandbox_mode, Some("read-only"));
    assert_eq!(auto_review_enabled, Some(true));
    assert_eq!(session_id, Some("session-a"));
    assert_eq!(thread_id, Some("thread-a"));
    assert_eq!(json["agent_name"].as_str(), Some("/root"));
    assert!(json.get("forked_from_thread_id").is_none());
    assert!(json.get("parent_thread_id").is_none());
    assert!(json.get("subagent_kind").is_none());
    assert!(json.get("session_source").is_none());
}

#[test]
fn turn_metadata_state_includes_root_fork_lineage() {
    let temp_dir = TempDir::new().expect("temp dir");
    let cwd = temp_dir.path().abs();
    let permission_profile = PermissionProfile::read_only();
    let source_thread_id =
        ThreadId::from_string("11111111-1111-4111-8111-111111111111").expect("thread id");

    let state = TurnMetadataState::new(
        "session-a".to_string(),
        "thread-a".to_string(),
        Some(source_thread_id),
        /*parent_thread_id*/ None,
        &SessionSource::Exec,
        /*thread_source*/ None,
        "turn-a".to_string(),
        cwd,
        &permission_profile,
        WindowsSandboxLevel::Disabled,
        /*enforce_managed_network*/ false,
        /*auto_review_enabled*/ false,
        &model_info_from_slug("gpt-5.4"),
    );

    let header = test_turn_metadata_header(&state);
    let json: Value = serde_json::from_str(&header).expect("json");

    assert_eq!(
        json["forked_from_thread_id"].as_str(),
        Some("11111111-1111-4111-8111-111111111111")
    );
    assert!(json.get("parent_thread_id").is_none());
    assert!(json.get("subagent_kind").is_none());
}

#[test]
fn turn_metadata_state_includes_thread_spawn_subagent_parent_without_fork() {
    let temp_dir = TempDir::new().expect("temp dir");
    let cwd = temp_dir.path().abs();
    let permission_profile = PermissionProfile::read_only();
    let parent_thread_id =
        ThreadId::from_string("22222222-2222-4222-8222-222222222222").expect("thread id");

    let state = TurnMetadataState::new(
        "session-a".to_string(),
        "thread-a".to_string(),
        /*forked_from_thread_id*/ None,
        Some(parent_thread_id),
        &SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
            parent_thread_id,
            depth: 1,
            agent_path: Some(AgentPath::root().join("worker").expect("agent path")),
            agent_nickname: None,
            agent_role: None,
        }),
        /*thread_source*/ None,
        "turn-a".to_string(),
        cwd,
        &permission_profile,
        WindowsSandboxLevel::Disabled,
        /*enforce_managed_network*/ false,
        /*auto_review_enabled*/ false,
        &model_info_from_slug("gpt-5.4"),
    );

    let header = test_turn_metadata_header(&state);
    let json: Value = serde_json::from_str(&header).expect("json");

    assert!(json.get("forked_from_thread_id").is_none());
    assert_eq!(
        json["parent_thread_id"].as_str(),
        Some("22222222-2222-4222-8222-222222222222")
    );
    assert_eq!(json["subagent_kind"].as_str(), Some("thread_spawn"));
    assert_eq!(json["agent_name"].as_str(), Some("/root/worker"));
}

#[test]
fn turn_metadata_state_omits_fork_lineage_for_context_inheriting_subagent() {
    let temp_dir = TempDir::new().expect("temp dir");
    let cwd = temp_dir.path().abs();
    let permission_profile = PermissionProfile::read_only();
    let parent_thread_id =
        ThreadId::from_string("33333333-3333-4333-8333-333333333333").expect("thread id");

    let state = TurnMetadataState::new(
        "session-a".to_string(),
        "thread-a".to_string(),
        Some(parent_thread_id),
        Some(parent_thread_id),
        &SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
            parent_thread_id,
            depth: 1,
            agent_path: None,
            agent_nickname: None,
            agent_role: None,
        }),
        /*thread_source*/ None,
        "turn-a".to_string(),
        cwd,
        &permission_profile,
        WindowsSandboxLevel::Disabled,
        /*enforce_managed_network*/ false,
        /*auto_review_enabled*/ false,
        &model_info_from_slug("gpt-5.4"),
    );

    let header = test_turn_metadata_header(&state);
    let json: Value = serde_json::from_str(&header).expect("json");

    assert!(json.get("forked_from_thread_id").is_none());
    assert!(json.get(FORKED_FROM_ORDINAL_EXCLUSIVE_KEY).is_none());
    assert_eq!(
        json["parent_thread_id"].as_str(),
        Some("33333333-3333-4333-8333-333333333333")
    );
    assert_eq!(json["subagent_kind"].as_str(), Some("thread_spawn"));
    // V1 subagents have no canonical agent path and are intentionally unsupported by
    // agent-name-addressed history and notes; their metadata falls back to the root agent.
    assert_eq!(json["agent_name"].as_str(), Some("/root"));

    let mcp_metadata = state
        .current_meta_value_for_mcp_request(test_mcp_turn_metadata_context())
        .expect("MCP request metadata");
    assert_eq!(
        mcp_metadata["forked_from_thread_id"].as_str(),
        Some("33333333-3333-4333-8333-333333333333")
    );
}

#[test]
fn turn_metadata_state_includes_known_parent_for_non_thread_spawn_subagents_without_fork() {
    let temp_dir = TempDir::new().expect("temp dir");
    let cwd = temp_dir.path().abs();
    let permission_profile = PermissionProfile::read_only();
    let parent_thread_id =
        ThreadId::from_string("44444444-4444-4444-8444-444444444444").expect("thread id");
    let sources = [
        (SubAgentSource::Review, "review"),
        (SubAgentSource::Other("guardian".to_string()), "guardian"),
    ];

    for (subagent_source, subagent_kind) in sources {
        let state = TurnMetadataState::new(
            "session-a".to_string(),
            "thread-a".to_string(),
            /*forked_from_thread_id*/ None,
            Some(parent_thread_id),
            &SessionSource::SubAgent(subagent_source),
            /*thread_source*/ None,
            "turn-a".to_string(),
            cwd.clone(),
            &permission_profile,
            WindowsSandboxLevel::Disabled,
            /*enforce_managed_network*/ false,
            /*auto_review_enabled*/ false,
            &model_info_from_slug("gpt-5.4"),
        );

        let header = test_turn_metadata_header(&state);
        let json: Value = serde_json::from_str(&header).expect("json");

        assert!(json.get("forked_from_thread_id").is_none());
        assert_eq!(
            json["parent_thread_id"].as_str(),
            Some("44444444-4444-4444-8444-444444444444")
        );
        assert_eq!(json["subagent_kind"].as_str(), Some(subagent_kind));
        assert_eq!(json["agent_name"].as_str(), Some("/root"));
    }
}

#[test]
fn turn_metadata_state_includes_model_and_reasoning_effort_only_in_request_meta() {
    let temp_dir = TempDir::new().expect("temp dir");
    let cwd = temp_dir.path().abs();
    let permission_profile = PermissionProfile::read_only();

    let state = TurnMetadataState::new(
        "session-a".to_string(),
        "thread-a".to_string(),
        /*forked_from_thread_id*/ None,
        /*parent_thread_id*/ None,
        &SessionSource::Exec,
        /*thread_source*/ None,
        "turn-a".to_string(),
        cwd,
        &permission_profile,
        WindowsSandboxLevel::Disabled,
        /*enforce_managed_network*/ false,
        /*auto_review_enabled*/ false,
        &model_info_from_slug("gpt-5.4"),
    );

    let header = test_turn_metadata_header(&state);
    let header_json: Value = serde_json::from_str(&header).expect("json");
    assert_eq!(header_json["agent_name"].as_str(), Some("/root"));
    assert!(header_json.get("model").is_none());
    assert!(header_json.get("reasoning_effort").is_none());

    let meta = state
        .current_meta_value_for_mcp_request(test_mcp_turn_metadata_context())
        .expect("turn metadata should be present");
    assert!(meta.get("agent_name").is_none());
    assert!(meta.get("request_kind").is_none());
    assert_eq!(meta["model"].as_str(), Some("gpt-5.4"));
    assert_eq!(meta["reasoning_effort"].as_str(), Some("high"));
    assert_eq!(meta[AUTO_REVIEW_ENABLED_KEY].as_bool(), Some(true));
    assert_eq!(
        meta[NODE_REPL_AUTO_REVIEW_REQUIRED_KEY].as_bool(),
        Some(true)
    );

    let meta_without_reasoning_effort = state
        .current_meta_value_for_mcp_request(ExecutionMetadata {
            model: "gpt-5.4",
            reasoning_effort: None,
            node_repl_disabled: false,
            auto_review_enabled: false,
            node_repl_auto_review_required: false,
        })
        .expect("turn metadata should be present");
    assert_eq!(
        meta_without_reasoning_effort["model"].as_str(),
        Some("gpt-5.4")
    );
    assert!(
        meta_without_reasoning_effort
            .get("reasoning_effort")
            .is_none()
    );
}

#[tokio::test]
async fn execution_metadata_applies_captured_settings_to_responses_metadata() {
    let (_session, mut turn) = make_session_and_context().await;
    let config = Arc::make_mut(&mut turn.config);
    config.approvals_reviewer = codex_protocol::config_types::ApprovalsReviewer::AutoReview;
    config.permissions.approval_policy =
        crate::config::Constrained::allow_any(codex_protocol::protocol::AskForApproval::OnRequest);
    update_turn_settings_for_test(&mut turn, |settings| {
        let model_info = Arc::make_mut(&mut settings.model_info);
        model_info.slug = "captured-step-model".to_string();
        model_info.node_repl_auto_review_required = true;
        model_info.node_repl_disabled = true;
    });
    let step_context = StepContext::for_test(Arc::new(turn));

    let mut metadata = step_context
        .turn
        .turn_metadata_state
        .to_responses_metadata("window-a".to_string(), CodexResponsesRequestKind::Turn);
    ExecutionMetadata::from_settings(&step_context.settings).apply_to(&mut metadata);
    let metadata = metadata.turn_metadata_value().expect("turn metadata");

    assert_eq!(metadata["model"], "captured-step-model");
    assert_eq!(metadata[AUTO_REVIEW_ENABLED_KEY], true);
    assert_eq!(metadata[NODE_REPL_AUTO_REVIEW_REQUIRED_KEY], true);
    assert_eq!(metadata[NODE_REPL_DISABLED_KEY], true);
}

#[tokio::test]
async fn client_metadata_cannot_claim_guardian_routing_affinity() {
    let uri = "wss://metadata-affinity.chatgpt.com/backend-api/codex/responses"
        .parse()
        .unwrap();
    let mut headers = http::HeaderMap::new();
    headers.insert(
        http::header::SET_COOKIE,
        http::HeaderValue::from_static("__oailb=private-parent-pin; Path=/; Secure; Max-Age=3600"),
    );
    let affinity =
        codex_http_client::ChatGptRoutingAffinity::from_response(&uri, &headers).unwrap();
    for (subagent, request_parent) in [
        (Some("guardian"), "parent"),
        (Some("guardian"), "other-parent"),
        (None, "parent"),
    ] {
        let (session, mut turn) = make_session_and_context().await;
        Arc::get_mut(&mut turn.turn_metadata_state)
            .unwrap()
            .subagent_header = subagent.map(str::to_owned);
        turn.turn_metadata_state
            .update_responsesapi_client_metadata(
                codex_protocol::turn_input::ResponsesApiClientMetadataUpdate {
                    replacement: Some(HashMap::from([(
                        "parent_response_id".to_owned(),
                        request_parent.to_owned(),
                    )])),
                    patch: None,
                },
            );
        session
            .services
            .thread_extension_data
            .insert(crate::guardian::PendingReviewRouting(Some(Arc::new(
                crate::guardian::ParentResponse {
                    id: "parent".to_owned(),
                    routing_affinity: Some(affinity.clone()),
                },
            ))));
        let step = StepContext::for_test(Arc::new(turn));
        let metadata = session
            .responses_metadata(&step, CodexResponsesRequestKind::Turn)
            .await;
        assert_eq!(metadata.parent_response_id, None);
        assert!(metadata.parent_routing_affinity.is_none());
        assert!(
            !metadata
                .turn_metadata_json()
                .unwrap()
                .contains("private-parent-pin")
        );
        assert!(
            !serde_json::to_string(&metadata.client_metadata("test"))
                .unwrap()
                .contains("private-parent-pin")
        );
        assert!(!format!("{:?}", metadata.compatibility_headers()).contains("private-parent-pin"));
    }
}

#[test]
fn turn_metadata_state_marks_user_input_requested_during_turn_only_for_mcp_request_meta() {
    let temp_dir = TempDir::new().expect("temp dir");
    let cwd = temp_dir.path().abs();
    let permission_profile = PermissionProfile::read_only();

    let state = TurnMetadataState::new(
        "session-a".to_string(),
        "thread-a".to_string(),
        /*forked_from_thread_id*/ None,
        /*parent_thread_id*/ None,
        &SessionSource::Exec,
        /*thread_source*/ None,
        "turn-a".to_string(),
        cwd,
        &permission_profile,
        WindowsSandboxLevel::Disabled,
        /*enforce_managed_network*/ false,
        /*auto_review_enabled*/ false,
        &model_info_from_slug("gpt-5.4"),
    );

    let header = test_turn_metadata_header(&state);
    let header_json: Value = serde_json::from_str(&header).expect("json");
    assert!(
        header_json
            .get(USER_INPUT_REQUESTED_DURING_TURN_KEY)
            .is_none()
    );

    let meta = state
        .current_meta_value_for_mcp_request(test_mcp_turn_metadata_context())
        .expect("turn metadata should be present");
    assert!(meta.get(USER_INPUT_REQUESTED_DURING_TURN_KEY).is_none());

    state.mark_user_input_requested_during_turn();

    let header = test_turn_metadata_header(&state);
    let header_json: Value = serde_json::from_str(&header).expect("json");
    assert!(
        header_json
            .get(USER_INPUT_REQUESTED_DURING_TURN_KEY)
            .is_none()
    );

    let meta = state
        .current_meta_value_for_mcp_request(test_mcp_turn_metadata_context())
        .expect("turn metadata should be present");
    assert_eq!(
        meta.get(USER_INPUT_REQUESTED_DURING_TURN_KEY)
            .and_then(Value::as_bool),
        Some(true)
    );
}

#[tokio::test]
async fn child_metadata_snapshot_excludes_parent_review_and_routing_fields() {
    let (_, turn) = make_session_and_context().await;
    let state = &turn.turn_metadata_state;
    let client_metadata = HashMap::from([
        ("cost_center".to_string(), "before".to_string()),
        ("thread_id".to_string(), "parent-thread".to_string()),
        ("turn_id".to_string(), "parent-turn".to_string()),
        (
            "mcp_request_meta".to_string(),
            r#"{"selected_connector_ids":["parent-connector"]}"#.to_string(),
        ),
        (
            "parent_response_id".to_string(),
            "parent-response".to_string(),
        ),
        (
            "misalignment_override".to_string(),
            r#"{"review_target":"parent-only"}"#.to_string(),
        ),
    ]);
    state.update_responsesapi_client_metadata(ResponsesApiClientMetadataUpdate {
        replacement: Some(client_metadata),
        ..Default::default()
    });
    let snapshot = state.client_metadata_for_child();
    state.update_responsesapi_client_metadata(ResponsesApiClientMetadataUpdate {
        patch: Some(HashMap::from([(
            "cost_center".to_string(),
            "after".to_string(),
        )])),
        ..Default::default()
    });
    assert_eq!(
        [snapshot, state.client_metadata_for_child()],
        ["before", "after"]
            .map(|value| HashMap::from([("cost_center".to_string(), value.to_string(),)])),
    );
}

#[test]
fn turn_metadata_state_ignores_client_reserved_metadata_before_start() {
    let temp_dir = TempDir::new().expect("temp dir");
    let cwd = temp_dir.path().abs();
    let permission_profile = PermissionProfile::read_only();

    let state = TurnMetadataState::new(
        "session-a".to_string(),
        "thread-a".to_string(),
        /*forked_from_thread_id*/ None,
        /*parent_thread_id*/ None,
        &SessionSource::Exec,
        /*thread_source*/ None,
        "turn-a".to_string(),
        cwd,
        &permission_profile,
        WindowsSandboxLevel::Disabled,
        /*enforce_managed_network*/ false,
        /*auto_review_enabled*/ false,
        &model_info_from_slug("gpt-5.4"),
    );
    let client_metadata = HashMap::from([
        (
            LEGACY_CODE_MODE_TOOL_NAMES_KEY.to_string(),
            "client-supplied".to_string(),
        ),
        (
            TOOL_NAMESPACES_INFO_KEY.to_string(),
            "client-supplied".to_string(),
        ),
        (
            "turn_started_at_unix_ms".to_string(),
            "client-supplied".to_string(),
        ),
        (
            "forked_from_thread_id".to_string(),
            "client-supplied".to_string(),
        ),
        (
            "parent_thread_id".to_string(),
            "client-supplied".to_string(),
        ),
        ("parent_turn_id".to_string(), "client-supplied".to_string()),
        (ROOT_TURN_ID_KEY.to_string(), "client-supplied".to_string()),
        ("subagent_kind".to_string(), "client-supplied".to_string()),
        (
            "history_initialization".to_string(),
            "client-supplied".to_string(),
        ),
        (
            SANDBOX_MODE_KEY.to_string(),
            "danger-full-access".to_string(),
        ),
        (AUTO_REVIEW_ENABLED_KEY.to_string(), "true".to_string()),
        (
            NODE_REPL_AUTO_REVIEW_REQUIRED_KEY.to_string(),
            "true".to_string(),
        ),
        (NODE_REPL_DISABLED_KEY.to_string(), "true".to_string()),
    ]);
    state.update_responsesapi_client_metadata(ResponsesApiClientMetadataUpdate {
        replacement: Some(client_metadata),
        ..Default::default()
    });

    let header = test_turn_metadata_header(&state);
    let json: Value = serde_json::from_str(&header).expect("json");

    assert!(json.get(LEGACY_CODE_MODE_TOOL_NAMES_KEY).is_none());
    assert!(json.get(TOOL_NAMESPACES_INFO_KEY).is_none());
    assert!(json.get("turn_started_at_unix_ms").is_none());
    assert!(json.get("forked_from_thread_id").is_none());
    assert!(json.get("parent_thread_id").is_none());
    assert!(json.get("parent_turn_id").is_none());
    assert!(json.get(ROOT_TURN_ID_KEY).is_none());
    assert!(json.get("subagent_kind").is_none());
    assert!(json.get("history_initialization").is_none());
    assert_eq!(json[SANDBOX_MODE_KEY].as_str(), Some("read-only"));
    assert_eq!(json[AUTO_REVIEW_ENABLED_KEY].as_bool(), Some(false));
    assert_eq!(
        json[NODE_REPL_AUTO_REVIEW_REQUIRED_KEY].as_bool(),
        Some(false)
    );
    assert_eq!(json[NODE_REPL_DISABLED_KEY].as_bool(), Some(false));
}

#[test]
fn turn_metadata_state_merges_client_metadata_without_replacing_reserved_fields() {
    let temp_dir = TempDir::new().expect("temp dir");
    let cwd = temp_dir.path().abs();
    let permission_profile = PermissionProfile::read_only();
    let source_thread_id =
        ThreadId::from_string("44444444-4444-4444-8444-444444444444").expect("thread id");
    let parent_thread_id =
        ThreadId::from_string("55555555-5555-4555-8555-555555555555").expect("thread id");

    let state = TurnMetadataState::new(
        "session-a".to_string(),
        "thread-a".to_string(),
        Some(source_thread_id),
        Some(parent_thread_id),
        &SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
            parent_thread_id,
            depth: 1,
            agent_path: None,
            agent_nickname: None,
            agent_role: None,
        }),
        Some(ThreadSource::Feature("automation".to_string())),
        "turn-a".to_string(),
        cwd,
        &permission_profile,
        WindowsSandboxLevel::Disabled,
        /*enforce_managed_network*/ false,
        /*auto_review_enabled*/ false,
        &model_info_from_slug("gpt-5.4"),
    );
    state.set_responses_api_metadata(BTreeMap::from([
        ("codex_security_surface".to_string(), "sdk".to_string()),
        (ANALYTICS_ENABLED_KEY.to_string(), "false".to_string()),
        ("source".to_string(), " Configured_Source ".to_string()),
        (
            WINDOW_NUMBER_KEY.to_string(),
            "configured-value".to_string(),
        ),
        (
            FORKED_FROM_ORDINAL_EXCLUSIVE_KEY.to_string(),
            "configured-value".to_string(),
        ),
    ]));
    state.set_parent_turn_id("parent-turn-a".to_string());
    state.set_root_turn_id("root-turn-a".to_string());
    state.set_turn_trigger("goal".to_string());
    let client_metadata = HashMap::from([
        (
            "codex_security_surface".to_string(),
            "client-supplied".to_string(),
        ),
        ("fiber_run_id".to_string(), "fiber-123".to_string()),
        (ANALYTICS_ENABLED_KEY.to_string(), "true".to_string()),
        ("origin".to_string(), "東京".to_string()),
        ("workspace_kind".to_string(), "projectless".to_string()),
        ("source".to_string(), "client-source".to_string()),
        ("model".to_string(), "client-supplied".to_string()),
        ("codex_version".to_string(), "client-supplied".to_string()),
        (
            "reasoning_effort".to_string(),
            "client-supplied".to_string(),
        ),
        ("session_id".to_string(), "client-supplied".to_string()),
        ("thread_id".to_string(), "client-supplied".to_string()),
        ("agent_name".to_string(), "client-supplied".to_string()),
        ("installation_id".to_string(), "client-supplied".to_string()),
        (
            "x-codex-installation-id".to_string(),
            "client-supplied".to_string(),
        ),
        (
            "x-codex-parent-thread-id".to_string(),
            "client-supplied".to_string(),
        ),
        (
            "x-openai-subagent".to_string(),
            "client-supplied".to_string(),
        ),
        (
            "forked_from_thread_id".to_string(),
            "client-supplied".to_string(),
        ),
        (
            "parent_thread_id".to_string(),
            "client-supplied".to_string(),
        ),
        ("parent_turn_id".to_string(), "client-supplied".to_string()),
        (ROOT_TURN_ID_KEY.to_string(), "client-supplied".to_string()),
        ("subagent_kind".to_string(), "client-supplied".to_string()),
        (
            LEGACY_CODE_MODE_TOOL_NAMES_KEY.to_string(),
            "client-supplied".to_string(),
        ),
        (
            TOOL_NAMESPACES_INFO_KEY.to_string(),
            "client-supplied".to_string(),
        ),
        ("turn_id".to_string(), "client-supplied".to_string()),
        (WINDOW_ID_KEY.to_string(), "client-supplied".to_string()),
        (WINDOW_NUMBER_KEY.to_string(), "client-supplied".to_string()),
        (
            CONTEXT_WINDOW_ID_KEY.to_string(),
            "client-supplied".to_string(),
        ),
        (
            FORKED_FROM_ORDINAL_EXCLUSIVE_KEY.to_string(),
            "client-supplied".to_string(),
        ),
        ("thread_source".to_string(), "client-supplied".to_string()),
        (TURN_TRIGGER_KEY.to_string(), "client-supplied".to_string()),
        ("request_kind".to_string(), "client-supplied".to_string()),
        (
            "turn_started_at_unix_ms".to_string(),
            "client-supplied".to_string(),
        ),
    ]);
    state.update_responsesapi_client_metadata(ResponsesApiClientMetadataUpdate {
        replacement: Some(client_metadata),
        ..Default::default()
    });
    let header = test_turn_metadata_header(&state);
    assert!(header.is_ascii());
    assert!(!header.contains("東京"));
    let json: Value = serde_json::from_str(&header).expect("json");

    assert_eq!(json["fiber_run_id"].as_str(), Some("fiber-123"));
    assert_eq!(json[ANALYTICS_ENABLED_KEY].as_bool(), Some(false));
    assert_eq!(json["origin"].as_str(), Some("東京"));
    assert_eq!(json["workspace_kind"].as_str(), Some("projectless"));
    assert_eq!(json["codex_security_surface"].as_str(), Some("sdk"));
    assert_eq!(json["model"].as_str(), Some("client-supplied"));
    assert_eq!(json["reasoning_effort"].as_str(), Some("client-supplied"));
    assert_eq!(json["session_id"].as_str(), Some("session-a"));
    assert_eq!(json["thread_id"].as_str(), Some("thread-a"));
    assert!(json.get(LEGACY_CODE_MODE_TOOL_NAMES_KEY).is_none());
    assert_eq!(json["agent_name"].as_str(), Some("/root"));
    assert!(json.get(TOOL_NAMESPACES_INFO_KEY).is_none());
    assert!(json.get(INSTALLATION_ID_KEY).is_none());
    assert!(json.get("x-codex-installation-id").is_none());
    assert!(json.get("x-codex-parent-thread-id").is_none());
    assert!(json.get("x-openai-subagent").is_none());
    assert!(json.get("forked_from_thread_id").is_none());
    assert!(json.get(FORKED_FROM_ORDINAL_EXCLUSIVE_KEY).is_none());
    assert_eq!(
        json["parent_thread_id"].as_str(),
        Some("55555555-5555-4555-8555-555555555555")
    );
    assert_eq!(json["parent_turn_id"].as_str(), Some("parent-turn-a"));
    assert_eq!(json[ROOT_TURN_ID_KEY].as_str(), Some("root-turn-a"));
    assert_eq!(json["subagent_kind"].as_str(), Some("thread_spawn"));
    assert_eq!(json["thread_source"].as_str(), Some("automation"));
    assert_eq!(json[TURN_TRIGGER_KEY].as_str(), Some("goal"));
    assert_eq!(json["turn_id"].as_str(), Some("turn-a"));
    assert!(json.get("request_kind").is_none());
    assert!(json.get(WINDOW_ID_KEY).is_none());
    assert!(json.get(WINDOW_NUMBER_KEY).is_none());
    assert!(json.get(CONTEXT_WINDOW_ID_KEY).is_none());
    assert!(json.get("turn_started_at_unix_ms").is_none());

    let model_request_header = test_turn_responses_metadata_json(&state, "thread-a:1");
    let model_request_json: Value =
        serde_json::from_str(&model_request_header).expect("model request json");
    assert_eq!(model_request_json["request_kind"].as_str(), Some("turn"));
    assert_eq!(
        model_request_json["workspace_kind"].as_str(),
        Some("projectless")
    );
    assert_eq!(
        model_request_json[ROOT_TURN_ID_KEY].as_str(),
        Some("root-turn-a")
    );
    assert_eq!(
        model_request_json["thread_source"].as_str(),
        Some("automation")
    );
    assert_eq!(
        model_request_json["codex_security_surface"].as_str(),
        Some("sdk")
    );
    assert_eq!(
        model_request_json[WINDOW_ID_KEY].as_str(),
        Some("thread-a:1")
    );

    let compatibility_headers =
        test_turn_responses_metadata(&state, "thread-a:1").compatibility_headers();
    let compatibility_metadata: Value = serde_json::from_str(
        compatibility_headers
            .get("x-codex-turn-metadata")
            .expect("compatibility turn metadata header")
            .to_str()
            .expect("valid compatibility header"),
    )
    .expect("compatibility metadata json");
    assert!(
        compatibility_metadata
            .get(LEGACY_CODE_MODE_TOOL_NAMES_KEY)
            .is_none()
    );
    assert!(
        compatibility_metadata
            .get(TOOL_NAMESPACES_INFO_KEY)
            .is_none()
    );

    let meta = state
        .current_meta_value_for_mcp_request(test_mcp_turn_metadata_context())
        .expect("turn metadata should be present");
    assert_eq!(meta["model"].as_str(), Some("gpt-5.4"));
    assert_eq!(meta["codex_version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(meta["reasoning_effort"].as_str(), Some("high"));
    assert!(meta.get(LEGACY_CODE_MODE_TOOL_NAMES_KEY).is_none());
    assert!(meta.get(TOOL_NAMESPACES_INFO_KEY).is_none());
    assert!(meta.get(PARENT_TURN_ID_KEY).is_none());
    assert!(meta.get(ROOT_TURN_ID_KEY).is_none());
    assert!(meta.get(WINDOW_ID_KEY).is_none());
    assert!(meta.get("codex_security_surface").is_none());
    assert_eq!(meta[ANALYTICS_ENABLED_KEY].as_bool(), Some(false));
    let extension_meta = state
        .current_meta_value_for_extension_request(test_mcp_turn_metadata_context())
        .expect("extension metadata should be present");
    assert_eq!(extension_meta["codex_security_surface"], "sdk");
    assert_eq!(extension_meta["source"], " Configured_Source ");
    assert_eq!(extension_meta[TURN_TRIGGER_KEY], "goal");
    assert_eq!(extension_meta["model"], "gpt-5.4");
    assert!(extension_meta.get(TOOL_NAMESPACES_INFO_KEY).is_none());
    assert_eq!(state.current_turn_trigger(), Some("goal".to_string()));
    assert_eq!(model_request_json["source"], " Configured_Source ");
}

#[test_case::test_case(r#"{"review_target":"RB._~:-opaque"}"#, None; "target")]
#[test_case::test_case(r#"{"timestamp":1750000000}"#, Some(r#"{"timestamp":1750000000}"#); "legacy_timestamp")]
fn turn_metadata_state_overlays_compaction_only_on_compaction_requests(
    continuation: &str,
    compaction_override: Option<&str>,
) {
    let temp_dir = TempDir::new().expect("temp dir");
    let cwd = temp_dir.path().abs();
    let permission_profile = PermissionProfile::read_only();
    let state = TurnMetadataState::new(
        "session-a".to_string(),
        "thread-a".to_string(),
        /*forked_from_thread_id*/ None,
        /*parent_thread_id*/ None,
        &SessionSource::Exec,
        /*thread_source*/ None,
        "turn-a".to_string(),
        cwd,
        &permission_profile,
        WindowsSandboxLevel::Disabled,
        /*enforce_managed_network*/ false,
        /*auto_review_enabled*/ false,
        &model_info_from_slug("gpt-5.4"),
    );
    state.set_responses_api_metadata(BTreeMap::from([
        ("codex_security_surface".to_string(), "sdk".to_string()),
        (
            "misalignment_override".to_string(),
            r#"{"review_target":"RC"}"#.to_string(),
        ),
    ]));
    let ordinary_json: Value =
        serde_json::from_str(&test_turn_responses_metadata_json(&state, "thread-a:1"))
            .expect("json");
    assert!(ordinary_json.get("misalignment_override").is_none());
    let client_metadata = HashMap::from([
        ("compaction".to_string(), "client-supplied".to_string()),
        (
            "misalignment_override".to_string(),
            continuation.to_string(),
        ),
    ]);
    state.update_responsesapi_client_metadata(ResponsesApiClientMetadataUpdate {
        replacement: Some(client_metadata),
        ..Default::default()
    });

    let mcp_metadata = state
        .current_meta_value_for_mcp_request(test_mcp_turn_metadata_context())
        .expect("MCP metadata");
    assert_eq!(
        mcp_metadata["misalignment_override"].as_str(),
        compaction_override
    );

    let compact_header = test_compaction_responses_metadata_json(
        &state,
        "thread-a:2",
        CompactionTurnMetadata::new(
            CompactionTrigger::Auto,
            CompactionReason::ContextLimit,
            CompactionImplementation::ResponsesCompactionV2,
            CompactionPhase::MidTurn,
        ),
    );
    let compact_json: Value = serde_json::from_str(&compact_header).expect("json");
    assert_eq!(compact_json["request_kind"].as_str(), Some("compaction"));
    assert_eq!(compact_json["turn_id"].as_str(), Some("turn-a"));
    assert_eq!(compact_json[WINDOW_ID_KEY].as_str(), Some("thread-a:2"));
    assert_eq!(compact_json["codex_security_surface"].as_str(), Some("sdk"));
    assert_eq!(
        compact_json["misalignment_override"].as_str(),
        compaction_override
    );
    assert_eq!(
        compact_json["compaction"],
        serde_json::json!({
            "trigger": "auto",
            "reason": "context_limit",
            "implementation": "responses_compaction_v2",
            "phase": "mid_turn",
            "strategy": "memento",
        })
    );

    let regular_header = test_turn_responses_metadata_json(&state, "thread-a:3");
    let regular_json: Value = serde_json::from_str(&regular_header).expect("json");
    assert_eq!(regular_json["misalignment_override"], continuation);
    assert_eq!(regular_json["request_kind"].as_str(), Some("turn"));
    assert_eq!(regular_json[WINDOW_ID_KEY].as_str(), Some("thread-a:3"));
    assert_eq!(regular_json["codex_security_surface"].as_str(), Some("sdk"));
    assert!(regular_json.get("compaction").is_none());
}

#[test]
fn responses_api_metadata_rejects_reserved_keys() {
    for reserved_key in [
        "thread_source",
        TURN_TRIGGER_KEY,
        WINDOW_ID_KEY,
        CONTEXT_WINDOW_ID_KEY,
    ] {
        assert_eq!(
            validate_extra_metadata(
                BTreeMap::from([(reserved_key.to_string(), "sdk".to_string())]).iter()
            ),
            Err("responses_api_metadata contains a reserved key")
        );
    }
}

#[test]
fn responses_api_metadata_accepts_previously_valid_reserved_keys() {
    for legacy_key in [
        WINDOW_NUMBER_KEY,
        FORKED_FROM_ORDINAL_EXCLUSIVE_KEY,
        ANALYTICS_ENABLED_KEY,
    ] {
        assert_eq!(
            validate_extra_metadata(
                BTreeMap::from([(legacy_key.to_string(), "legacy-value".to_string())]).iter()
            ),
            Ok(())
        );
    }
}
