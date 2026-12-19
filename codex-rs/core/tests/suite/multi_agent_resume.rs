use anyhow::Result;
use codex_core::config::AgentRoleConfig;
use codex_features::Feature;
use codex_protocol::protocol::EventMsg;
use core_test_support::responses::ev_assistant_message;
use core_test_support::responses::ev_completed;
use core_test_support::responses::ev_function_call_with_namespace;
use core_test_support::responses::ev_response_created;
use core_test_support::responses::mount_sse_once_match;
use core_test_support::responses::sse;
use core_test_support::responses::sse_response;
use core_test_support::responses::start_mock_server;
use core_test_support::test_codex::test_codex;
use core_test_support::wait_for_event;
use pretty_assertions::assert_eq;
use serde_json::Value;
use serde_json::json;
use std::time::Duration;
use wiremock::Mock;
use wiremock::matchers::method;
use wiremock::matchers::path;

#[path = "multi_agent_restore_tests.rs"]
mod restore_tests;

const COLLABORATION_NAMESPACE: &str = "collaboration";
const ROLE_NAME: &str = "durable_worker";
const ROLE_MODEL: &str = "gpt-5.6-sol";
const ROLE_DEVELOPER_INSTRUCTIONS: &str = "Keep the durable worker role configuration.";
const SUBAGENT_DEVELOPER_INSTRUCTIONS: &str = "Use the default durable worker instructions.";

fn decoded_body(request: &wiremock::Request) -> Option<Vec<u8>> {
    let is_zstd = request
        .headers
        .get("content-encoding")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| {
            value
                .split(',')
                .any(|entry| entry.trim().eq_ignore_ascii_case("zstd"))
        });
    if is_zstd {
        zstd::stream::decode_all(std::io::Cursor::new(&request.body)).ok()
    } else {
        Some(request.body.clone())
    }
}

fn body_contains(request: &wiremock::Request, text: &str) -> bool {
    decoded_body(request)
        .and_then(|body| String::from_utf8(body).ok())
        .is_some_and(|body| body.contains(text))
}

fn request_has_model(request: &wiremock::Request, model: &str) -> bool {
    decoded_body(request)
        .and_then(|body| serde_json::from_slice::<Value>(&body).ok())
        .is_some_and(|body| body.get("model").and_then(Value::as_str) == Some(model))
}

fn request_has_input_type(request: &wiremock::Request, input_type: &str) -> bool {
    decoded_body(request)
        .and_then(|body| serde_json::from_slice::<Value>(&body).ok())
        .and_then(|body| body.get("input").and_then(Value::as_array).cloned())
        .is_some_and(|items| {
            items
                .iter()
                .any(|item| item.get("type").and_then(Value::as_str) == Some(input_type))
        })
}

async fn mount_root_collaboration_call(
    server: &wiremock::MockServer,
    prompt: &'static str,
    call_id: &'static str,
    tool_name: &'static str,
    arguments: &str,
) {
    let first_response_id = format!("resp-{call_id}-1");
    mount_sse_once_match(
        server,
        move |request: &wiremock::Request| {
            body_contains(request, prompt) && !request_has_model(request, ROLE_MODEL)
        },
        sse(vec![
            ev_response_created(&first_response_id),
            ev_function_call_with_namespace(call_id, COLLABORATION_NAMESPACE, tool_name, arguments),
            ev_completed(&first_response_id),
        ]),
    )
    .await;

    let second_response_id = format!("resp-{call_id}-2");
    let message_id = format!("msg-{call_id}-2");
    mount_sse_once_match(
        server,
        move |request: &wiremock::Request| {
            body_contains(request, call_id) && !request_has_model(request, ROLE_MODEL)
        },
        sse(vec![
            ev_response_created(&second_response_id),
            ev_assistant_message(&message_id, "collaboration completed"),
            ev_completed(&second_response_id),
        ]),
    )
    .await;
}

fn configure_multi_agent_v2_with_role(
    config: &mut codex_core::config::Config,
    model_provider_base_url: &str,
) {
    config
        .features
        .enable(Feature::Collab)
        .expect("test config should allow feature update");
    config
        .features
        .enable(Feature::MultiAgentV2)
        .expect("test config should allow feature update");
    config.multi_agent_v2.tool_namespace = Some(COLLABORATION_NAMESPACE.to_string());
    config.multi_agent_v2.require_spawn_agent_model = false;
    config.multi_agent_v2.disable_direct_message = false;
    config.multi_agent_v2.subagent_developer_instructions =
        Some(SUBAGENT_DEVELOPER_INSTRUCTIONS.to_string());
    // Keep the root, worker, grandchild, and sibling resident until explicit shutdown.
    config.multi_agent_v2.max_concurrent_threads_per_session = 4;
    let role_path = config.codex_home.join("durable-worker-role.toml");
    std::fs::write(
        &role_path,
        format!(
            "model = \"{ROLE_MODEL}\"\nmodel_reasoning_effort = \"high\"\ndeveloper_instructions = \"{ROLE_DEVELOPER_INSTRUCTIONS}\"\nsandbox_mode = \"read-only\"\nmodel_provider = \"mock\"\n\n[model_providers.mock]\nname = \"mock\"\nbase_url = \"{model_provider_base_url}\"\nenv_key = \"PATH\"\nwire_api = \"responses\"\n"
        ),
    )
    .expect("write durable worker role config");
    config.agent_roles.insert(
        ROLE_NAME.to_string(),
        AgentRoleConfig {
            description: Some("Durable worker role".to_string()),
            config_file: Some(role_path.to_path_buf()),
            nickname_candidates: None,
            fork_turns: None,
        },
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cold_followups_inherit_environments_from_the_parent() -> Result<()> {
    let server = start_mock_server().await;
    let configure = |config: &mut codex_core::config::Config| {
        config.model = Some(ROLE_MODEL.to_owned());
        for feature in [Feature::Collab, Feature::MultiAgentV2, Feature::Sqlite] {
            config
                .features
                .enable(feature)
                .expect("enable test feature");
        }
        config.multi_agent_v2.tool_namespace = Some(COLLABORATION_NAMESPACE.to_string());
        config.multi_agent_v2.require_spawn_agent_model = false;
        config.agent_max_depth = 2;
        config.multi_agent_v2.max_concurrent_threads_per_session = 4;
    };
    let initial = test_codex()
        .with_config(move |config| {
            configure(config);
            config.multi_agent_v2.expose_spawn_agent_environment_ids = true;
        })
        .build_with_auto_env(&server)
        .await?;
    let environment = initial
        .executor_environment()
        .selection()
        .environment_id
        .clone();

    // Root -> worker -> two siblings. Only the second sibling has an executor.
    for (prompt, call, tool, args) in [
        (
            "start the team",
            "spawn-team",
            "spawn_agent",
            json!({"task_name": "worker", "message": "create siblings", "fork_turns": "none"}),
        ),
        (
            "create siblings",
            "spawn-first",
            "spawn_agent",
            json!({"task_name": "first", "message": "first task", "fork_turns": "none", "environment_ids": []}),
        ),
        (
            "spawn-first",
            "spawn-second",
            "spawn_agent",
            json!({"task_name": "second", "message": "second task", "fork_turns": "none", "environment_ids": [environment]}),
        ),
        (
            "restart the team",
            "wake-first",
            "followup_task",
            json!({"target": "/root/worker/first", "message": "wake your sibling"}),
        ),
        (
            "wake your sibling",
            "wake-second",
            "followup_task",
            json!({"target": "/root/worker/second", "message": "continue your task"}),
        ),
    ] {
        mount_sse_once_match(
            &server,
            move |request: &wiremock::Request| {
                // Match incoming messages and tool results, skipping the sender's tool arguments.
                let body: Value =
                    serde_json::from_slice(&decoded_body(request).expect("request body"))
                        .expect("Responses request");
                body["input"].as_array().is_some_and(|items| {
                    items.iter().any(|item| {
                        item["type"] != "function_call" && item.to_string().contains(prompt)
                    })
                })
            },
            sse(vec![
                ev_response_created(call),
                ev_function_call_with_namespace(
                    call,
                    COLLABORATION_NAMESPACE,
                    tool,
                    &args.to_string(),
                ),
                ev_completed(call),
            ]),
        )
        .await;
    }
    Mock::given(method("POST"))
        .and(path("/v1/responses"))
        .respond_with(sse_response(sse(vec![ev_completed("done")])))
        .with_priority(/*p*/ 10)
        .mount(&server)
        .await;
    let mut created = initial.thread_manager.subscribe_thread_created();
    initial.submit_turn("start the team").await?;
    let mut next_child =
        async || tokio::time::timeout(Duration::from_secs(10), created.recv()).await;
    let worker = next_child().await??;
    let first = next_child().await??;
    let second = next_child().await??;
    for id in [first, second, worker] {
        let child = initial.thread_manager.get_thread(id).await?;
        wait_for_event(&child, |event| matches!(event, EventMsg::TurnComplete(_))).await;
        child.shutdown_and_wait().await?;
    }
    let resumed = test_codex()
        .with_config(configure)
        .restart_with_auto_env(&server, &initial)
        .await?;
    assert_eq!(
        resumed.thread_manager.list_thread_ids().await,
        vec![resumed.session_configured.thread_id]
    );

    resumed.submit_turn("restart the team").await?;
    let first = resumed.thread_manager.get_thread(first).await?;
    wait_for_event(&first, |event| matches!(event, EventMsg::TurnComplete(_))).await;
    assert!(first.environment_selections().await.is_empty());
    let second = resumed.thread_manager.get_thread(second).await?;
    let worker = resumed.thread_manager.get_thread(worker).await?;
    assert_eq!(
        second.environment_selections().await,
        worker.environment_selections().await
    );
    assert_eq!(
        second
            .thread_settings_snapshot()
            .await
            .spawn_environment_ids,
        Some(vec![environment])
    );
    Ok(())
}
