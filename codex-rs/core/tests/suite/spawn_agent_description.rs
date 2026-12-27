#![cfg(not(target_os = "windows"))]
#![allow(clippy::unwrap_used)]

use anyhow::Result;
use codex_features::Feature;
use core_test_support::responses::ev_completed;
use core_test_support::responses::ev_response_created;
use core_test_support::responses::mount_sse_once;
use core_test_support::responses::namespace_child_tool;
use core_test_support::responses::sse;
use core_test_support::responses::start_mock_server;
use core_test_support::test_codex::test_codex;
use pretty_assertions::assert_eq;
use test_case::test_case;

const MULTI_AGENT_V2_NAMESPACE: &str = "agents";
const SPAWN_AGENT_TOOL_NAME: &str = "spawn_agent";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spawn_agent_requires_agent_type_without_configured_roles() -> Result<()> {
    let server = start_mock_server().await;
    let response = mount_sse_once(
        &server,
        sse(vec![ev_response_created("resp1"), ev_completed("resp1")]),
    )
    .await;
    let test = test_codex()
        .with_config(|config| {
            config
                .features
                .enable(Feature::Collab)
                .expect("test config should allow feature update");
            config
                .features
                .enable(Feature::MultiAgentV2)
                .expect("test config should allow feature update");
        })
        .build_with_auto_env(&server)
        .await?;

    test.submit_turn("hello").await?;

    let body = response.single_request().body_json();
    let tool = namespace_child_tool(&body, MULTI_AGENT_V2_NAMESPACE, SPAWN_AGENT_TOOL_NAME)
        .expect("spawn_agent tool");
    let required = tool["parameters"]["required"]
        .as_array()
        .expect("required spawn_agent arguments");
    assert!(required.iter().any(|name| name == "agent_type"));
    Ok(())
}

#[test_case(true, false; "wait agent remains available without clock sleep")]
#[test_case(true, true; "wait agent remains available with clock sleep")]
#[test_case(false, false; "wait agent can be disabled without clock sleep")]
#[test_case(false, true; "wait agent can be disabled with clock sleep")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn multi_agent_v2_wait_agent_tool_follows_configuration(
    wait_agent_enabled: bool,
    sleep_tool_enabled: bool,
) -> Result<()> {
    let current_time_reminder = if sleep_tool_enabled {
        r#"
[features.current_time_reminder]
enabled = true
sleep_tool = true
"#
    } else {
        ""
    };
    let config_toml = format!(
        r#"
[features]
code_mode = false
code_mode_only = false

[features.multi_agent_v2]
enabled = true
wait_agent_enabled = {wait_agent_enabled}
{current_time_reminder}"#
    );
    let server = start_mock_server().await;
    let response = mount_sse_once(
        &server,
        sse(vec![ev_response_created("resp1"), ev_completed("resp1")]),
    )
    .await;
    let test = test_codex()
        .with_pre_build_hook(move |home| {
            std::fs::write(home.join("config.toml"), &config_toml)
                .expect("write multi-agent configuration");
        })
        .build_with_auto_env(&server)
        .await?;

    test.submit_turn("hello").await?;

    let request = response.single_request();
    let body = request.body_json();
    assert!(namespace_child_tool(&body, MULTI_AGENT_V2_NAMESPACE, SPAWN_AGENT_TOOL_NAME).is_some());
    assert_eq!(
        namespace_child_tool(&body, MULTI_AGENT_V2_NAMESPACE, "wait_agent").is_some(),
        wait_agent_enabled
    );
    assert_eq!(
        namespace_child_tool(&body, "clock", "sleep").is_some(),
        sleep_tool_enabled
    );
    assert_eq!(
        request
            .message_input_texts("developer")
            .iter()
            .any(|message| {
                message.contains(
                "When calling `wait_agent`, prefer longer waits (minutes) to avoid busy polling.",
            )
            }),
        wait_agent_enabled
    );

    Ok(())
}
