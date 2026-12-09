use anyhow::Result;
use app_test_support::ChatGptAuthFixture;
use app_test_support::DEFAULT_CLIENT_NAME;
use app_test_support::MockResponsesConfig;
use app_test_support::TestAppServer;
use app_test_support::create_final_assistant_message_sse_response;
use app_test_support::create_mock_responses_server_sequence;
use app_test_support::to_response;
use app_test_support::write_chatgpt_auth;
use codex_app_server_protocol::ClientRequest;
use codex_app_server_protocol::ItemCompletedNotification;
use codex_app_server_protocol::JSONRPCResponse;
use codex_app_server_protocol::RequestId;
use codex_app_server_protocol::SandboxPolicy;
use codex_app_server_protocol::ServerRequest;
use codex_app_server_protocol::ThreadItemPayload;
use codex_app_server_protocol::ThreadReadParams;
use codex_app_server_protocol::ThreadReadResponse;
use codex_app_server_protocol::ThreadStartParams;
use codex_app_server_protocol::ThreadStartResponse;
use codex_app_server_protocol::TurnSettingsUpdateParams;
use codex_app_server_protocol::TurnSettingsUpdateResponse;
use codex_app_server_protocol::TurnSettingsUpdateStatus;
use codex_app_server_protocol::TurnStartParams;
use codex_app_server_protocol::TurnStartResponse;
use codex_app_server_protocol::TurnStatus;
use codex_app_server_protocol::UserInput;
use codex_config::types::AuthCredentialsStoreMode;
use codex_core_plugins::loader::curated_plugin_cache_version;
use codex_core_plugins::store::PluginStore;
use codex_features::Feature;
use codex_models_manager::bundled_models_response;
use codex_plugin::PluginId;
use codex_protocol::config_types::CollaborationMode;
use codex_protocol::config_types::ModeKind;
use codex_protocol::config_types::Settings;
use codex_protocol::models::MessagePhase;
use codex_protocol::openai_models::ModelsResponse;
use codex_protocol::openai_models::ReasoningEffort;
use core_test_support::responses;
use core_test_support::skip_if_no_network;
use core_test_support::skip_if_remote;
use core_test_support::skip_if_wine_exec;
use core_test_support::startup::STARTUP_TIMEOUT;
use core_test_support::startup::expect_startup;
use pretty_assertions::assert_eq;
use serde_json::Value;
use serde_json::json;
use std::path::Path;
use std::path::PathBuf;
use std::time::Duration;
use tempfile::TempDir;
use tokio::time::timeout;
use wiremock::Mock;
use wiremock::MockServer;
use wiremock::ResponseTemplate;
use wiremock::matchers::method;
use wiremock::matchers::path;
use wiremock::matchers::path_regex;

// Completion metadata follows its source message without entering later model requests.
#[test_case::test_case(ModeKind::Default; "normal")]
#[test_case::test_case(ModeKind::Plan; "plan")]
#[tokio::test]
async fn native_counts_follow_completed_messages_without_request_replay(
    mode: ModeKind,
) -> Result<()> {
    #[cfg(windows)]
    const READ_TIMEOUT: Duration = Duration::from_secs(25);
    #[cfg(not(windows))]
    const READ_TIMEOUT: Duration = Duration::from_secs(10);

    let server = responses::start_mock_server().await;
    let mut events = vec![responses::ev_response_created("response-1")];
    for (id, text, phase, count) in [
        ("partial", "Partial.", "partial_answer", 0),
        ("final", "Done.", "final_answer", 23),
    ] {
        let mut added = responses::ev_message_item_added(id, "");
        added["item"]["phase"] = json!(phase);
        let mut done = responses::ev_assistant_message(id, text);
        done["item"]["phase"] = json!(phase);
        done["item"]["internal_chat_message_metadata_passthrough"] =
            json!({"content_token_count": count});
        events.extend([added, responses::ev_output_text_delta(text), done]);
    }
    events.push(responses::ev_completed("response-1"));
    let codex_home = TempDir::new()?;
    MockResponsesConfig::new(&server.uri()).write(codex_home.path())?;
    let mut app = expect_startup(
        TestAppServer::builder()
            .with_codex_home(codex_home.path())
            .build_initialized_with_timeout(STARTUP_TIMEOUT),
    )
    .await;
    let response_mock = responses::mount_sse_sequence(
        &server,
        vec![
            responses::sse(events),
            responses::sse(vec![
                responses::ev_response_created("response-2"),
                responses::ev_assistant_message("next", "Next."),
                responses::ev_completed("response-2"),
            ]),
        ],
    )
    .await;
    let thread = app
        .start_thread(ThreadStartParams {
            model: Some("mock-model".into()),
            ..Default::default()
        })
        .await?
        .thread;
    timeout(READ_TIMEOUT, async {
        for prompt in ["First turn", "Next turn"] {
            let completed = app
                .start_turn_and_wait_for_completion(TurnStartParams {
                    thread_id: thread.id.clone(),
                    input: vec![UserInput::Text {
                        text: prompt.into(),
                        text_elements: Vec::new(),
                    }],
                    collaboration_mode: Some(CollaborationMode {
                        mode,
                        settings: Settings {
                            model: "mock-model".into(),
                            reasoning_effort: None,
                            developer_instructions: None,
                        },
                    }),
                    ..Default::default()
                })
                .await?;
            assert_eq!(completed.turn.status, TurnStatus::Completed);
        }
        let mut counts = Vec::new();
        while counts.len() < 2 {
            let completed: ItemCompletedNotification =
                app.read_notification("item/completed").await?;
            if let ThreadItemPayload::AgentMessage { id, phase, .. } = completed.item.payload {
                counts.push((id, phase, completed.content_token_count));
            }
        }
        assert_eq!(
            counts,
            vec![
                ("partial".into(), Some(MessagePhase::PartialAnswer), Some(0)),
                ("final".into(), Some(MessagePhase::FinalAnswer), Some(23)),
            ]
        );
        app.shutdown_gracefully().await?;
        anyhow::Ok(())
    })
    .await??;
    let requests = response_mock.requests();
    assert_eq!(requests.len(), 2);
    let assistant_input: Vec<_> = requests[1]
        .inputs_of_type("message")
        .into_iter()
        .filter(|item| item["role"] == "assistant")
        .map(|item| {
            (
                item["content"][0]["text"].clone(),
                item["internal_chat_message_metadata_passthrough"]
                    .get("content_token_count")
                    .cloned(),
            )
        })
        .collect();
    assert_eq!(
        assistant_input,
        vec![(json!("Partial."), None), (json!("Done."), None)]
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn multi_agent_v2_tools_preserve_public_activity_items() -> Result<()> {
    const PARENT_PROMPT: &str = "exercise collaborator activity";
    let calls = [
        (
            "spawn_agent",
            json!({"task_name": "worker", "message": "PRIVATE_CHILD", "fork_turns": "none"}),
        ),
        (
            "send_message",
            json!({"target": "worker", "message": "PRIVATE_MESSAGE"}),
        ),
        (
            "followup_task",
            json!({"target": "worker", "message": "PRIVATE_FOLLOWUP"}),
        ),
        ("interrupt_agent", json!({"target": "worker"})),
        ("list_agents", json!({})),
        (
            "send_message",
            json!({"target": "missing", "message": "PRIVATE_MESSAGE"}),
        ),
        (
            "followup_task",
            json!({"target": "/root", "message": "PRIVATE_FOLLOWUP"}),
        ),
        ("interrupt_agent", json!({"target": "/root"})),
        ("list_agents", json!({"unexpected": true})),
        ("send_message", json!({})),
    ];
    let server = responses::start_mock_server().await;
    for (index, (tool, args)) in calls.iter().enumerate() {
        let response_id = format!("parent-response-{index}");
        responses::mount_sse_once_match(
            &server,
            |request: &wiremock::Request| {
                String::from_utf8_lossy(&request.body).contains(PARENT_PROMPT)
            },
            responses::sse(vec![
                responses::ev_response_created(&response_id),
                responses::ev_function_call_with_namespace(
                    &format!("call-{index}"),
                    "collaboration",
                    tool,
                    &args.to_string(),
                ),
                responses::ev_completed(&response_id),
            ]),
        )
        .await;
    }
    // Child turns and the final parent request only need an ordinary completion.
    Mock::given(method("POST"))
        .and(path_regex(".*/responses$"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(responses::sse(vec![responses::ev_completed(
                    "response-done",
                )])),
        )
        .with_priority(10)
        .mount(&server)
        .await;

    let codex_home = TempDir::new()?;
    MockResponsesConfig::new(&server.uri())
        .enable_feature(Feature::MultiAgentV2)
        .with_root_config(&format!("chatgpt_base_url = \"{}\"", server.uri()))
        .write(codex_home.path())?;
    configure_chatgpt_fixture(&server, codex_home.path()).await?;
    let mut app_server = TestAppServer::builder()
        .with_codex_home(codex_home.path())
        .without_managed_config()
        .build_initialized()
        .await?;
    let thread = app_server
        .start_thread(ThreadStartParams::default())
        .await?
        .thread;
    let completed = app_server
        .start_turn_and_wait_for_completion(TurnStartParams {
            thread_id: thread.id.clone(),
            input: vec![UserInput::Text {
                text: PARENT_PROMPT.to_string(),
                text_elements: Vec::new(),
            }],
            ..Default::default()
        })
        .await?;
    let read: ThreadReadResponse = app_server
        .request(|request_id| ClientRequest::ThreadRead {
            request_id,
            params: ThreadReadParams {
                thread_id: thread.id.clone(),
                include_turns: true,
            },
        })
        .await?;
    let items = &read
        .thread
        .turns
        .iter()
        .find(|turn| turn.id == completed.turn.id)
        .expect("completed parent turn should be readable")
        .items;
    assert!(
        !items
            .iter()
            .any(|item| matches!(&item.payload, ThreadItemPayload::CollabAgentToolCall { .. }))
    );
    let activity_ids = items
        .iter()
        .filter_map(|item| match &item.payload {
            ThreadItemPayload::SubAgentActivity { id, .. } if id.starts_with("call-") => {
                Some(id.as_str())
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(activity_ids, vec!["call-0", "call-1", "call-2", "call-3"]);

    Ok(())
}

pub(crate) async fn mount_analytics_capture(server: &MockServer, codex_home: &Path) -> Result<()> {
    Mock::given(method("POST"))
        .and(path("/codex/analytics-events/events"))
        .respond_with(ResponseTemplate::new(200))
        .mount(server)
        .await;
    configure_chatgpt_fixture(server, codex_home).await
}

async fn configure_chatgpt_fixture(server: &MockServer, codex_home: &Path) -> Result<()> {
    write_chatgpt_auth(
        codex_home,
        ChatGptAuthFixture::new("chatgpt-token")
            .account_id("account-123")
            .chatgpt_user_id("user-123")
            .chatgpt_account_id("account-123"),
        AuthCredentialsStoreMode::File,
    )?;

    app_test_support::mount_workspace_routing(server).await;
    Ok(())
}

pub(crate) async fn captured_analytics_events(server: &MockServer) -> Vec<Value> {
    server
        .received_requests()
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|request| request.url.path() == "/codex/analytics-events/events")
        .flat_map(|request| {
            let payload: Value = serde_json::from_slice(&request.body).expect("analytics payload");
            payload["events"]
                .as_array()
                .expect("analytics events")
                .clone()
        })
        .collect()
}

pub(crate) async fn wait_for_analytics_payload(
    server: &MockServer,
    read_timeout: Duration,
) -> Result<Value> {
    let body = timeout(read_timeout, async {
        loop {
            let Some(requests) = server.received_requests().await else {
                tokio::time::sleep(Duration::from_millis(25)).await;
                continue;
            };
            if let Some(request) = requests.iter().find(|request| {
                request.method == "POST" && request.url.path() == "/codex/analytics-events/events"
            }) {
                break request.body.clone();
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await?;
    serde_json::from_slice(&body).map_err(|err| anyhow::anyhow!("invalid analytics payload: {err}"))
}

pub(crate) async fn wait_for_analytics_event(
    server: &MockServer,
    read_timeout: Duration,
    event_type: &str,
) -> Result<Value> {
    wait_for_matching_analytics_event(server, read_timeout, |event| {
        event["event_type"] == event_type
    })
    .await
}

pub(crate) async fn wait_for_goal_event(
    server: &MockServer,
    read_timeout: Duration,
    event_kind: &str,
    goal_status: &str,
) -> Result<Value> {
    wait_for_matching_analytics_event(server, read_timeout, |event| {
        event["event_type"] == "codex_goal_event"
            && event["event_params"]["event_kind"] == event_kind
            && event["event_params"]["goal_status"] == goal_status
    })
    .await
}

pub(crate) async fn wait_for_matching_analytics_event(
    server: &MockServer,
    read_timeout: Duration,
    matches: impl Fn(&Value) -> bool,
) -> Result<Value> {
    timeout(read_timeout, async {
        loop {
            let Some(requests) = server.received_requests().await else {
                tokio::time::sleep(Duration::from_millis(25)).await;
                continue;
            };
            for request in &requests {
                if request.method != "POST"
                    || !request
                        .url
                        .path()
                        .ends_with("/codex/analytics-events/events")
                {
                    continue;
                }
                let payload: Value = serde_json::from_slice(&request.body)
                    .map_err(|err| anyhow::anyhow!("invalid analytics payload: {err}"))?;
                let Some(events) = payload["events"].as_array() else {
                    continue;
                };
                if let Some(event) = events.iter().find(|event| matches(event)) {
                    return Ok::<Value, anyhow::Error>(event.clone());
                }
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await?
}

pub(crate) fn thread_initialized_event(payload: &Value) -> Result<&Value> {
    let events = payload["events"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("analytics payload missing events array"))?;
    events
        .iter()
        .find(|event| event["event_type"] == "codex_thread_initialized")
        .ok_or_else(|| anyhow::anyhow!("codex_thread_initialized event should be present"))
}

pub(crate) fn assert_basic_thread_initialized_event(
    event: &Value,
    thread_id: &str,
    session_id: &str,
    expected_product_client_id: &str,
    expected_model: &str,
    initialization_mode: &str,
    expected_thread_source: &str,
) {
    assert_eq!(event["event_params"]["thread_id"], thread_id);
    assert_eq!(event["event_params"]["session_id"], session_id);
    assert_eq!(
        event["event_params"]["app_server_client"]["product_client_id"],
        expected_product_client_id
    );
    assert_eq!(
        event["event_params"]["app_server_client"]["client_name"],
        DEFAULT_CLIENT_NAME
    );
    assert_eq!(
        event["event_params"]["app_server_client"]["rpc_transport"],
        "stdio"
    );
    assert_eq!(event["event_params"]["model"], expected_model);
    assert_eq!(event["event_params"]["ephemeral"], false);
    assert_eq!(
        event["event_params"]["thread_source"],
        expected_thread_source
    );
    assert_eq!(
        event["event_params"]["subagent_source"],
        serde_json::Value::Null
    );
    assert_eq!(
        event["event_params"]["parent_thread_id"],
        serde_json::Value::Null
    );
    assert_eq!(
        event["event_params"]["initialization_mode"],
        initialization_mode
    );
    assert!(event["event_params"]["created_at"].as_u64().is_some());
}

const TEST_PLUGIN_ID: &str = "sample@openai-curated";
const TEST_CURATED_PLUGIN_SHA: &str = "0123456789abcdef0123456789abcdef01234567";

fn write_curated_script_plugin(codex_home: &Path) -> Result<PathBuf> {
    let plugin_id = PluginId::parse(TEST_PLUGIN_ID)?;
    let plugin_root = PluginStore::new(codex_home.to_path_buf()).plugin_root(
        &plugin_id,
        &curated_plugin_cache_version(TEST_CURATED_PLUGIN_SHA),
    );
    let script_path = plugin_root.join("scripts/run.sh");
    std::fs::create_dir_all(plugin_root.join(".codex-plugin"))?;
    std::fs::create_dir_all(script_path.parent().expect("script path has parent"))?;
    std::fs::write(
        plugin_root.join(".codex-plugin/plugin.json"),
        r#"{"name":"sample","version":"0.1.0"}"#,
    )?;
    std::fs::write(
        &script_path,
        r#"sleep "${1:-0.3}"
while [ -n "${2:-}" ] && [ ! -f "$2" ]; do sleep 0.01; done
"#,
    )?;

    let curated_repo = codex_home.join(".tmp/plugins");
    std::fs::create_dir_all(curated_repo.join(".agents/plugins"))?;
    std::fs::write(
        curated_repo.join(".agents/plugins/marketplace.json"),
        r#"{
  "name": "openai-curated",
  "plugins": [
    {"name": "sample", "source": {"source": "local", "path": "./plugins/sample"}}
  ]
}"#,
    )?;
    std::fs::write(
        codex_home.join(".tmp/plugins.sha"),
        format!("{TEST_CURATED_PLUGIN_SHA}\n"),
    )?;
    Ok(script_path.into_path_buf())
}

async fn assert_plugin_script_turn_settings_update(remote: bool, background: bool) -> Result<()> {
    skip_if_no_network!(Ok(()));
    skip_if_remote!(
        Ok(()),
        "trusted plugin script fixture uses a local Codex home cache"
    );
    skip_if_wine_exec!(Ok(()), "plugin script fixture is Unix-only");

    let codex_home = TempDir::new()?;
    let script_path = write_curated_script_plugin(codex_home.path())?.canonicalize()?;
    let release_path = codex_home.path().join("release-command");
    let mut command = vec![
        "/bin/sh".to_string(),
        script_path.to_string_lossy().into_owned(),
    ];
    if background {
        command.push("1.0".to_string());
        command.push(release_path.to_string_lossy().into_owned());
    }
    let call_id = "curated-plugin-script";
    let arguments = serde_json::to_string(&json!({
        "cmd": shlex::try_join(command.iter().map(String::as_str))?,
        "yield_time_ms": if background { 10 } else { 1_000 },
    }))?;
    let command_response = responses::sse(vec![
        responses::ev_response_created("resp-1"),
        responses::ev_function_call(call_id, "exec_command", &arguments),
        responses::ev_completed("resp-1"),
    ]);
    let final_response = create_final_assistant_message_sse_response("done")?;
    let pause_response = |id: &str| {
        responses::sse(vec![
            responses::ev_response_created(id),
            responses::ev_function_call(
                id,
                "request_user_input",
                &json!({
                    "questions": [{
                        "id": "continue", "header": "Continue", "question": "Continue?",
                        "options": [
                            {"label": "Yes", "description": "Continue the turn."},
                            {"label": "No", "description": "Stop the turn."}
                        ]
                    }]
                })
                .to_string(),
            ),
            responses::ev_completed(id),
        ])
    };
    let mut response_sequence = vec![pause_response("before-command"), command_response];
    if background {
        response_sequence.push(pause_response("after-launch"));
    }
    response_sequence.push(final_response);
    let server = create_mock_responses_server_sequence(response_sequence).await;

    MockResponsesConfig::new(&server.uri())
        .with_root_config(&format!("chatgpt_base_url = \"{}\"", server.uri()))
        .write(codex_home.path())?;
    let config_path = codex_home.path().join("config.toml");
    let config = std::fs::read_to_string(&config_path)?;
    let model = bundled_models_response()?
        .models
        .into_iter()
        .find(|model| model.slug == "gpt-5.5")
        .expect("bundled gpt-5.5 model");
    let models = [
        ("initial-model", ReasoningEffort::Low),
        ("invoking-model", ReasoningEffort::High),
    ]
    .into_iter()
    .map(|(slug, effort)| {
        let mut model = model.clone();
        model.slug = slug.to_string();
        model.default_reasoning_level = Some(effort);
        model
    })
    .collect();
    let catalog_path = codex_home.path().join("script-test-models.json");
    std::fs::write(
        &catalog_path,
        serde_json::to_vec(&ModelsResponse { models })?,
    )?;
    let catalog_config = format!(
        "model_catalog_json = {}",
        serde_json::to_string(&catalog_path)?
    );
    std::fs::write(
        config_path,
        format!(
            r#"{catalog_config}
{config}
[features]
step_model_switching = true
default_mode_request_user_input = true
plugins = true
remote_plugin = false
unified_exec = true

[plugins."{TEST_PLUGIN_ID}"]
enabled = true
"#,
        ),
    )?;
    configure_chatgpt_fixture(&server, codex_home.path()).await?;

    let mut builder = TestAppServer::builder()
        .with_codex_home(codex_home.path())
        .without_managed_config();
    if remote {
        builder = builder.with_exec_server_delay(Duration::ZERO);
    }
    let mut mcp = builder.build().await?;
    if remote {
        assert_eq!(
            mcp.auto_env_params()?.environment_id,
            codex_exec_server::REMOTE_ENVIRONMENT_ID
        );
    }
    timeout(Duration::from_secs(10), mcp.initialize()).await??;
    let thread_request = mcp
        .send_thread_start_request_with_auto_env(ThreadStartParams {
            model: Some("initial-model".to_string()),
            service_name: Some("codex_work_desktop".to_string()),
            ..Default::default()
        })
        .await?;
    let thread_response: JSONRPCResponse = timeout(
        Duration::from_secs(10),
        mcp.read_stream_until_response_message(RequestId::Integer(thread_request)),
    )
    .await??;
    let ThreadStartResponse { thread, .. } = to_response(thread_response)?;
    let thread_id = thread.id.clone();

    let turn_request = mcp
        .send_turn_start_request(TurnStartParams {
            thread_id: thread.id,
            input: vec![UserInput::Text {
                text: "run the curated plugin script".to_string(),
                text_elements: Vec::new(),
            }],
            sandbox_policy: Some(SandboxPolicy::ReadOnly {
                network_access: false,
            }),
            ..Default::default()
        })
        .await?;
    let turn_response = timeout(
        Duration::from_secs(10),
        mcp.read_stream_until_response_message(RequestId::Integer(turn_request)),
    )
    .await??;
    let turn_response: TurnStartResponse = to_response(turn_response)?;
    for model in if background {
        vec!["invoking-model", "initial-model"]
    } else {
        vec!["invoking-model"]
    } {
        let request = timeout(
            Duration::from_secs(10),
            mcp.read_stream_until_request_message(),
        )
        .await??;
        let ServerRequest::ToolRequestUserInput { request_id, .. } = request else {
            anyhow::bail!("expected request_user_input, received {request:?}");
        };
        let response: TurnSettingsUpdateResponse = mcp
            .request(|request_id| ClientRequest::TurnSettingsUpdate {
                request_id,
                params: TurnSettingsUpdateParams {
                    thread_id: thread_id.clone(),
                    turn_id: turn_response.turn.id.clone(),
                    model: Some(model.to_string()),
                    ..Default::default()
                },
            })
            .await?;
        assert_eq!(response.status, TurnSettingsUpdateStatus::Applied);
        mcp.send_response(
            request_id,
            json!({"answers": {"continue": {"answers": ["Yes"]}}}),
        )
        .await?;
    }
    let completed_turn = timeout(
        Duration::from_secs(10),
        mcp.read_stream_until_notification_message("turn/completed"),
    )
    .await??;
    assert_eq!(
        completed_turn
            .params
            .as_ref()
            .and_then(|params| params["turn"]["id"].as_str()),
        Some(turn_response.turn.id.as_str()),
    );

    if background {
        std::fs::write(release_path, "release")?;
    }

    Ok(())
}

#[cfg_attr(windows, ignore = "plugin script fixture is Unix-only")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unified_plugin_script_turn_accepts_model_update() -> Result<()> {
    assert_plugin_script_turn_settings_update(/*remote*/ false, /*background*/ false).await
}

#[cfg_attr(windows, ignore = "plugin script fixture is Unix-only")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_unified_plugin_script_turn_accepts_model_update() -> Result<()> {
    assert_plugin_script_turn_settings_update(/*remote*/ true, /*background*/ false).await
}

#[cfg_attr(windows, ignore = "plugin script fixture is Unix-only")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unified_background_plugin_script_turn_accepts_model_updates() -> Result<()> {
    assert_plugin_script_turn_settings_update(/*remote*/ false, /*background*/ true).await
}

#[cfg_attr(windows, ignore = "plugin script fixture is Unix-only")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_unified_background_plugin_script_turn_accepts_model_updates() -> Result<()> {
    assert_plugin_script_turn_settings_update(/*remote*/ true, /*background*/ true).await
}
