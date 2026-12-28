#![cfg(not(target_os = "windows"))]
#![allow(clippy::unwrap_used)]

use anyhow::Result;
use codex_features::Feature;
use core_test_support::responses::ev_completed;
use core_test_support::responses::ev_response_created;
use core_test_support::responses::mount_sse_once;
use core_test_support::responses::sse;
use core_test_support::responses::start_mock_server;
use core_test_support::test_codex::test_codex;
use pretty_assertions::assert_eq;
use serde_json::Value;
use test_case::test_case;

fn exec_tool_description(body: &Value) -> &str {
    body["tools"]
        .as_array()
        .expect("tools array")
        .iter()
        .find(|tool| tool["name"] == "exec")
        .and_then(|tool| tool["description"].as_str())
        .expect("exec tool description")
}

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
    let declaration = exec_tool_description(&body)
        .lines()
        .find(|line| line.starts_with("tools.agents__spawn_agent(args:"))
        .expect("spawn_agent declaration");
    assert!(declaration.contains("agent_type:"));
    Ok(())
}

#[test_case(true, false; "wait agent remains available without clock sleep")]
#[test_case(true, true; "wait agent remains available with clock sleep")]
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
    let description = exec_tool_description(&body);
    assert!(description.contains("tools.agents__spawn_agent(args:"));
    assert_eq!(
        description.contains("agents__wait_agent("),
        wait_agent_enabled
    );
    assert_eq!(
        request.tool_by_name("clock", "sleep").is_some(),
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
