use anyhow::Result;
use app_test_support::MockResponsesConfig;
use app_test_support::TestAppServer;
use app_test_support::create_fake_rollout;
use codex_app_server_protocol::ReviewDelivery;
use codex_app_server_protocol::ReviewStartParams;
use codex_app_server_protocol::ReviewStartResponse;
use codex_app_server_protocol::ReviewTarget;
use codex_app_server_protocol::ThreadForkParams;
use codex_app_server_protocol::ThreadForkResponse;
use codex_app_server_protocol::ThreadSource;
use codex_app_server_protocol::ThreadStartParams;
use codex_app_server_protocol::ThreadStartResponse;
use codex_app_server_protocol::TurnStartParams;
use codex_app_server_protocol::TurnStartResponse;
use codex_app_server_protocol::TurnSteerParams;
use codex_app_server_protocol::TurnSteerResponse;
use codex_app_server_protocol::UserInput as V2UserInput;
use codex_features::Feature;
use core_test_support::responses;
use core_test_support::skip_if_no_network;
use pretty_assertions::assert_eq;
use serde_json::json;
use std::collections::HashMap;
use tempfile::TempDir;
use tokio::time::timeout;

// Bazel CI can spend tens of seconds starting app-server subprocesses or
// processing turn RPCs under load.
const DEFAULT_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

#[tokio::test]
async fn turn_start_forwards_client_metadata_to_responses_request_v2() -> Result<()> {
    skip_if_no_network!(Ok(()));

    let server = responses::start_mock_server().await;
    let response_mock = responses::mount_sse_once(
        &server,
        responses::sse(vec![
            responses::ev_response_created("resp-1"),
            responses::ev_assistant_message("msg-1", "Done"),
            responses::ev_completed("resp-1"),
        ]),
    )
    .await;

    let codex_home = TempDir::new()?;
    MockResponsesConfig::new(&server.uri())
        .with_provider_config("supports_websockets = false")
        .write(codex_home.path())?;

    let mut mcp = TestAppServer::builder()
        .with_codex_home(codex_home.path())
        .build_initialized_with_timeout(DEFAULT_READ_TIMEOUT)
        .await?;

    let thread_req = mcp
        .send_thread_start_request_with_auto_env(ThreadStartParams {
            thread_source: Some(ThreadSource::Feature("automation".to_string())),
            ..Default::default()
        })
        .await?;
    let ThreadStartResponse { thread, .. } =
        timeout(DEFAULT_READ_TIMEOUT, mcp.read_response(thread_req)).await??;

    let client_metadata = HashMap::from([
        (
            "parent_response_id".to_string(),
            "client-correlation".to_string(),
        ),
        ("fiber_run_id".to_string(), "fiber-start-123".to_string()),
        ("origin".to_string(), "gaas".to_string()),
        (
            "context_window_id".to_string(),
            "client-supplied".to_string(),
        ),
        ("turn_trigger".to_string(), "client-supplied".to_string()),
    ]);
    let turn_req = mcp
        .send_turn_start_request(TurnStartParams {
            thread_id: thread.id,
            client_user_message_id: None,
            input: vec![V2UserInput::Text {
                text: "Hello".to_string(),
                text_elements: Vec::new(),
            }],
            turn_trigger: Some("user".to_string()),
            responsesapi_client_metadata: Some(client_metadata.clone()),
            ..Default::default()
        })
        .await?;
    let TurnStartResponse { turn } =
        timeout(DEFAULT_READ_TIMEOUT, mcp.read_response(turn_req)).await??;

    timeout(
        DEFAULT_READ_TIMEOUT,
        mcp.read_stream_until_notification_message("turn/completed"),
    )
    .await??;

    let request = response_mock.single_request();
    assert_eq!(
        request.header("x-codex-exclude").as_deref(),
        Some("tools,usage.attribution")
    );
    let metadata = request
        .header("x-codex-turn-metadata")
        .as_deref()
        .map(parse_json_header)
        .expect("x-codex-turn-metadata header should be present");
    let body = request.body_json();
    let body_turn_metadata = parse_json_header(
        body["client_metadata"]["x-codex-turn-metadata"]
            .as_str()
            .expect("turn metadata"),
    );
    assert_eq!(
        (
            metadata["parent_response_id"].as_str(),
            body_turn_metadata["parent_response_id"].as_str(),
            body["client_metadata"].get("parent_response_id"),
        ),
        (Some("client-correlation"), Some("client-correlation"), None),
    );
    assert_eq!(metadata["fiber_run_id"].as_str(), Some("fiber-start-123"));
    assert_eq!(metadata["origin"].as_str(), Some("gaas"));
    assert_eq!(metadata["thread_source"].as_str(), Some("automation"));
    assert_eq!(metadata["turn_trigger"].as_str(), Some("user"));
    assert_eq!(metadata["turn_id"].as_str(), Some(turn.id.as_str()));
    assert!(metadata.get("installation_id").is_some());
    assert!(metadata.get("session_id").is_some());
    assert_eq!(
        metadata["window_id"].as_str(),
        request.header("x-codex-window-id").as_deref()
    );
    assert_eq!(metadata["window_number"].as_u64(), Some(0));
    assert!(
        metadata["context_window_id"]
            .as_str()
            .is_some_and(|window_id| uuid::Uuid::parse_str(window_id).is_ok())
    );

    Ok(())
}

#[tokio::test]
async fn turn_start_sends_fork_lineage_in_turn_metadata_for_thread_fork_v2() -> Result<()> {
    skip_if_no_network!(Ok(()));

    let server = responses::start_mock_server().await;
    let response_mock = responses::mount_sse_once(
        &server,
        responses::sse(vec![
            responses::ev_response_created("resp-1"),
            responses::ev_assistant_message("msg-1", "Done"),
            responses::ev_completed("resp-1"),
        ]),
    )
    .await;

    let codex_home = TempDir::new()?;
    MockResponsesConfig::new(&server.uri())
        .with_provider_config("supports_websockets = false")
        .write(codex_home.path())?;

    let source_thread_id = create_fake_rollout(
        codex_home.path(),
        "2025-01-05T12-00-00",
        "2025-01-05T12:00:00Z",
        "Saved user message",
        Some("mock_provider"),
        /*git_info*/ None,
    )?;

    let mut mcp = TestAppServer::builder()
        .with_codex_home(codex_home.path())
        .without_auto_env()
        .build_initialized_with_timeout(DEFAULT_READ_TIMEOUT)
        .await?;

    let ThreadForkResponse { thread, .. } =
        fork_fake_rollout_thread(&mut mcp, source_thread_id.clone()).await?;

    let turn_req = mcp
        .send_turn_start_request(TurnStartParams {
            thread_id: thread.id.clone(),
            client_user_message_id: None,
            input: vec![V2UserInput::Text {
                text: "Continue".to_string(),
                text_elements: Vec::new(),
            }],
            ..Default::default()
        })
        .await?;
    let TurnStartResponse { turn } =
        timeout(DEFAULT_READ_TIMEOUT, mcp.read_response(turn_req)).await??;

    timeout(
        DEFAULT_READ_TIMEOUT,
        mcp.read_stream_until_notification_message("turn/completed"),
    )
    .await??;

    let request = response_mock.single_request();
    let metadata = request
        .header("x-codex-turn-metadata")
        .as_deref()
        .map(parse_json_header)
        .expect("x-codex-turn-metadata header should be present");
    assert_eq!(
        metadata["forked_from_thread_id"].as_str(),
        Some(source_thread_id.as_str())
    );
    assert!(metadata.get("forked_from_ordinal_exclusive").is_none());
    assert_eq!(metadata["thread_id"].as_str(), Some(thread.id.as_str()));
    assert_eq!(metadata["turn_id"].as_str(), Some(turn.id.as_str()));

    Ok(())
}

#[tokio::test]
async fn review_start_sends_parent_lineage_in_turn_metadata_for_thread_fork_v2() -> Result<()> {
    skip_if_no_network!(Ok(()));

    let review_payload = serde_json::json!({
        "findings": [],
        "overall_correctness": "good",
        "overall_explanation": "Done",
        "overall_confidence_score": 0.5
    })
    .to_string();
    let server = responses::start_mock_server().await;
    let response_mock = responses::mount_sse_once(
        &server,
        responses::sse(vec![
            responses::ev_response_created("resp-1"),
            responses::ev_assistant_message("msg-1", &review_payload),
            responses::ev_completed("resp-1"),
        ]),
    )
    .await;

    let codex_home = TempDir::new()?;
    MockResponsesConfig::new(&server.uri())
        .with_provider_config("supports_websockets = false")
        .write(codex_home.path())?;

    let source_thread_id = create_fake_rollout(
        codex_home.path(),
        "2025-01-05T12-00-00",
        "2025-01-05T12:00:00Z",
        "Saved user message",
        Some("mock_provider"),
        /*git_info*/ None,
    )?;

    let mut mcp = TestAppServer::builder()
        .with_codex_home(codex_home.path())
        .without_auto_env()
        .build_initialized_with_timeout(DEFAULT_READ_TIMEOUT)
        .await?;

    let ThreadForkResponse { thread, .. } =
        fork_fake_rollout_thread(&mut mcp, source_thread_id.clone()).await?;

    let review_req = mcp
        .send_review_start_request(ReviewStartParams {
            thread_id: thread.id.clone(),
            delivery: Some(ReviewDelivery::Inline),
            target: ReviewTarget::Custom {
                instructions: "Review the fork".to_string(),
            },
        })
        .await?;
    let ReviewStartResponse {
        review_thread_id, ..
    } = timeout(DEFAULT_READ_TIMEOUT, mcp.read_response(review_req)).await??;
    assert_eq!(review_thread_id, thread.id);

    timeout(
        DEFAULT_READ_TIMEOUT,
        mcp.read_stream_until_notification_message("turn/completed"),
    )
    .await??;

    let request = response_mock.single_request();
    let metadata = request
        .header("x-codex-turn-metadata")
        .as_deref()
        .map(parse_json_header)
        .expect("x-codex-turn-metadata header should be present");
    assert_eq!(
        request.header("x-openai-subagent").as_deref(),
        Some("review")
    );
    assert!(metadata.get("forked_from_thread_id").is_none());
    assert_eq!(
        metadata["parent_thread_id"].as_str(),
        Some(review_thread_id.as_str())
    );
    let review_request_thread_id = metadata["thread_id"]
        .as_str()
        .expect("review request thread_id should be present");
    assert!(review_request_thread_id != review_thread_id.as_str());
    assert_eq!(
        request
            .header("x-codex-window-id")
            .as_deref()
            .and_then(|window_id| window_id.split_once(':').map(|(thread_id, _)| thread_id)),
        Some(review_request_thread_id)
    );
    assert!(metadata["turn_id"].as_str().is_some());

    Ok(())
}

#[test_case::test_case("none", false; "v2 fresh")]
#[test_case::test_case("all", false; "v2 fork")]
#[test_case::test_case("none", true; "v2 fresh with raw events")]
#[tokio::test]
async fn subagents_inherit_spawn_metadata_without_live_parent_updates(
    fork_turns: &str,
    experimental_raw_events: bool,
) -> Result<()> {
    skip_if_no_network!(Ok(()));

    let spawn_args = json!({
        "task_name": "worker",
        "message": "Inspect the example",
        "fork_turns": fork_turns,
        "model": "gpt-5.6-sol",
    });
    let namespace = "collaboration";
    let parent_wait = responses::ev_completed("parent-wait");
    let child_wait = responses::ev_response_created("child-spawn");
    let server = responses::start_websocket_server(vec![
        vec![
            vec![responses::ev_completed("parent-warm")],
            vec![
                responses::ev_function_call_with_namespace(
                    "spawn-worker",
                    namespace,
                    "spawn_agent",
                    &spawn_args.to_string(),
                ),
                responses::ev_completed("parent-spawn"),
            ],
            vec![parent_wait.clone()],
        ],
        vec![
            vec![responses::ev_completed("child-warm")],
            vec![
                child_wait.clone(),
                responses::ev_function_call_with_namespace(
                    "spawn-grandchild",
                    namespace,
                    "spawn_agent",
                    &spawn_args.to_string(),
                ),
                responses::ev_completed("child-spawn"),
            ],
            vec![responses::ev_completed("child-done")],
        ],
        vec![
            vec![responses::ev_completed("grandchild-warm")],
            vec![responses::ev_completed("grandchild-done")],
        ],
    ])
    .await;
    // Spawned agents can submit their first turn before the warmup sends a frame.
    server.allow_skipping_warmup(/*connection_index*/ 1);
    server.allow_skipping_warmup(/*connection_index*/ 2);
    let _hold_parent = server.gate_response_event(&parent_wait);
    let release_child = server.gate_response_event(&child_wait);
    let codex_home = TempDir::new()?;
    MockResponsesConfig::new(&server.uri().replacen("ws://", "http://", 1))
        .with_model("gpt-5.6-sol")
        .with_provider_config("supports_websockets = true")
        .with_provider_config("supports_standalone_web_search = true")
        .enable_feature(Feature::StandaloneWebSearch)
        .with_root_config("web_search = \"live\"")
        .with_extra_config("[agents]\nmax_depth = 3\n[features.multi_agent_v2]\nenabled = true")
        .write(codex_home.path())?;
    let mut app_server = TestAppServer::builder()
        .with_codex_home(codex_home.path())
        .build_initialized_with_timeout(DEFAULT_READ_TIMEOUT)
        .await?;

    let thread_req = app_server
        .send_thread_start_request_with_auto_env(ThreadStartParams {
            experimental_raw_events,
            ..Default::default()
        })
        .await?;
    let ThreadStartResponse { thread, .. } =
        timeout(DEFAULT_READ_TIMEOUT, app_server.read_response(thread_req)).await??;
    server.wait_for_warmup(/*connection_index*/ 0).await?;
    let turn_req = app_server
        .send_turn_start_request(TurnStartParams {
            thread_id: thread.id.clone(),
            input: vec![V2UserInput::Text {
                text: "Delegate the example".to_string(),
                text_elements: Vec::new(),
            }],
            responsesapi_client_metadata: Some(HashMap::from([
                ("cost_center".to_string(), "before".to_string()),
                ("thread_id".to_string(), "spoofed-thread".to_string()),
                ("turn_id".to_string(), "spoofed-turn".to_string()),
                ("parent_response_id".to_string(), "root-only".to_string()),
                (
                    "mcp_request_meta".to_string(),
                    r#"{"selected_connector_ids":["parent-connector"]}"#.to_string(),
                ),
                (
                    "misalignment_override".to_string(),
                    r#"{"review_target":"root-only"}"#.to_string(),
                ),
            ])),
            ..Default::default()
        })
        .await?;
    let TurnStartResponse { turn } =
        timeout(DEFAULT_READ_TIMEOUT, app_server.read_response(turn_req)).await??;
    let child_first = server
        .wait_for_generation(/*connection_index*/ 1, /*generation_index*/ 0)
        .await?;

    let steer_req = app_server
        .send_turn_steer_request(TurnSteerParams {
            thread_id: thread.id.clone(),
            client_user_message_id: None,
            expected_turn_id: turn.id.clone(),
            input: vec![V2UserInput::Text {
                text: "Update cost attribution".to_string(),
                text_elements: Vec::new(),
            }],
            responsesapi_client_metadata: Some(HashMap::from([(
                "cost_center".to_string(),
                "after".to_string(),
            )])),
            responsesapi_client_metadata_patch: None,
            additional_context: None,
        })
        .await?;
    let _: TurnSteerResponse =
        timeout(DEFAULT_READ_TIMEOUT, app_server.read_response(steer_req)).await??;
    release_child.send(()).expect("child response is waiting");
    let child_next = server
        .wait_for_generation(/*connection_index*/ 1, /*generation_index*/ 1)
        .await?;
    let grandchild = server
        .wait_for_generation(/*connection_index*/ 2, /*generation_index*/ 0)
        .await?;

    let expected_exclusions = if experimental_raw_events {
        "tools"
    } else {
        "tools,usage.attribution"
    };
    for handshake in server.handshakes() {
        assert_eq!(
            handshake.header("x-codex-exclude").as_deref(),
            Some(expected_exclusions)
        );
    }
    for request in [&child_first, &grandchild] {
        let body = request.body_json();
        let tools = body["input"]
            .as_array()
            .and_then(|items| {
                items
                    .iter()
                    .rev()
                    .find(|item| item["type"] == "additional_tools")
            })
            .unwrap_or(&body);
        assert!(tools.to_string().contains("### `web__run`"));
    }
    let metadata = [child_first, child_next, grandchild].map(|request| {
        let body = request.body_json();
        let metadata = parse_json_header(
            body["client_metadata"]["x-codex-turn-metadata"]
                .as_str()
                .expect("canonical turn metadata"),
        );
        assert_eq!(metadata["thread_id"], body["client_metadata"]["thread_id"]);
        assert_eq!(metadata["turn_id"], body["client_metadata"]["turn_id"]);
        assert_ne!(metadata["thread_id"], json!(thread.id));
        assert_ne!(metadata["turn_id"], json!(turn.id));
        assert_ne!(metadata["thread_id"], json!("spoofed-thread"));
        assert_ne!(metadata["turn_id"], json!("spoofed-turn"));
        metadata
    });
    assert_eq!(
        metadata.each_ref().map(|metadata| (
            metadata["cost_center"].as_str(),
            metadata["misalignment_override"].as_str(),
            metadata["parent_response_id"].as_str(),
            metadata["mcp_request_meta"].as_str(),
        )),
        [(Some("before"), None, None, None); 3],
    );
    assert_eq!(metadata[0]["turn_id"], metadata[1]["turn_id"]);
    assert_eq!(metadata[0]["parent_turn_id"], json!(turn.id));
    assert_eq!(metadata[2]["parent_turn_id"], metadata[0]["turn_id"]);
    assert_ne!(metadata[2]["thread_id"], metadata[0]["thread_id"]);
    assert_ne!(metadata[2]["turn_id"], metadata[0]["turn_id"]);
    Ok(())
}

#[tokio::test]
async fn turn_start_forwards_client_metadata_to_responses_websocket_request_body_v2() -> Result<()>
{
    skip_if_no_network!(Ok(()));

    let websocket_server = responses::start_websocket_server(vec![vec![
        vec![
            responses::ev_response_created("warm-1"),
            responses::ev_completed("warm-1"),
        ],
        vec![
            responses::ev_response_created("resp-1"),
            responses::ev_assistant_message("msg-1", "Done"),
            responses::ev_completed("resp-1"),
        ],
    ]])
    .await;

    let codex_home = TempDir::new()?;
    MockResponsesConfig::new(&websocket_server.uri().replacen("ws://", "http://", 1))
        .with_provider_config("supports_websockets = true")
        .write(codex_home.path())?;

    let mut mcp = TestAppServer::builder()
        .with_codex_home(codex_home.path())
        .build_initialized_with_timeout(DEFAULT_READ_TIMEOUT)
        .await?;

    let thread_req = mcp
        .send_thread_start_request_with_auto_env(ThreadStartParams {
            thread_source: Some(ThreadSource::Feature("automation".to_string())),
            ..Default::default()
        })
        .await?;
    let ThreadStartResponse { thread, .. } =
        timeout(DEFAULT_READ_TIMEOUT, mcp.read_response(thread_req)).await??;

    let warmup = timeout(
        DEFAULT_READ_TIMEOUT,
        websocket_server.wait_for_request(/*connection_index*/ 0, /*request_index*/ 0),
    )
    .await?
    .body_json();
    let client_metadata = HashMap::from([
        (
            "parent_response_id".to_string(),
            "client-correlation".to_string(),
        ),
        ("fiber_run_id".to_string(), "fiber-start-123".to_string()),
        ("origin".to_string(), "gaas".to_string()),
    ]);
    let turn_req = mcp
        .send_turn_start_request(TurnStartParams {
            thread_id: thread.id,
            client_user_message_id: None,
            input: vec![V2UserInput::Text {
                text: "Hello".to_string(),
                text_elements: Vec::new(),
            }],
            turn_trigger: Some("user".to_string()),
            responsesapi_client_metadata: Some(client_metadata),
            ..Default::default()
        })
        .await?;
    let TurnStartResponse { turn } =
        timeout(DEFAULT_READ_TIMEOUT, mcp.read_response(turn_req)).await??;

    timeout(
        DEFAULT_READ_TIMEOUT,
        mcp.read_stream_until_notification_message("turn/completed"),
    )
    .await??;

    let request = timeout(
        DEFAULT_READ_TIMEOUT,
        websocket_server.wait_for_request(/*connection_index*/ 0, /*request_index*/ 1),
    )
    .await?
    .body_json();

    assert_eq!(warmup["type"].as_str(), Some("response.create"));
    assert_eq!(warmup["generate"].as_bool(), Some(false));
    assert_eq!(request["type"].as_str(), Some("response.create"));
    assert_eq!(request["previous_response_id"].as_str(), Some("warm-1"));

    let metadata = request["client_metadata"]["x-codex-turn-metadata"]
        .as_str()
        .map(parse_json_header)
        .expect("websocket x-codex-turn-metadata client metadata should be present");
    assert_eq!(
        (
            metadata["parent_response_id"].as_str(),
            request["client_metadata"].get("parent_response_id"),
        ),
        (Some("client-correlation"), None),
    );
    assert_eq!(metadata["fiber_run_id"].as_str(), Some("fiber-start-123"));
    assert_eq!(metadata["origin"].as_str(), Some("gaas"));
    assert_eq!(metadata["thread_source"].as_str(), Some("automation"));
    assert_eq!(metadata["turn_trigger"].as_str(), Some("user"));
    assert_eq!(metadata["turn_id"].as_str(), Some(turn.id.as_str()));
    assert!(metadata.get("session_id").is_some());
    assert_eq!(
        metadata["window_id"].as_str(),
        request["client_metadata"]["x-codex-window-id"].as_str()
    );
    assert!(
        metadata["context_window_id"]
            .as_str()
            .is_some_and(|window_id| uuid::Uuid::parse_str(window_id).is_ok())
    );

    websocket_server.shutdown().await;
    Ok(())
}

async fn fork_fake_rollout_thread(
    mcp: &mut TestAppServer,
    source_thread_id: String,
) -> Result<ThreadForkResponse> {
    let fork_req = mcp
        .send_thread_fork_request(ThreadForkParams {
            thread_id: source_thread_id,
            thread_source: Some(ThreadSource::User),
            ..Default::default()
        })
        .await?;
    timeout(DEFAULT_READ_TIMEOUT, mcp.read_response(fork_req)).await?
}

fn parse_json_header(value: &str) -> serde_json::Value {
    serde_json::from_str(value).expect("metadata header should contain valid JSON")
}
