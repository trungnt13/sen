//! Deferred MCP resource tools retain catalog text and execute through both discovery surfaces.

use super::super::rmcp_client::remote_aware_environment_id;
use super::super::rmcp_client::remote_aware_stdio_server_bin;
use anyhow::Result;
use codex_core::ConfigRefreshOutcome;
use codex_features::Feature;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::McpStartupStatus;
use core_test_support::apps_test_server::AppsTestServer;
use core_test_support::responses;
use core_test_support::skip_if_no_network;
use core_test_support::skip_if_wine_exec;
use core_test_support::test_codex::test_codex;
use core_test_support::wait_for_event_match;
use core_test_support::wait_for_mcp_server;
use pretty_assertions::assert_eq;
use serde_json::json;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn resource_helpers_yield_namespace_to_mcp_server() -> Result<()> {
    skip_if_no_network!(Ok(()));
    skip_if_wine_exec!(Ok(()), "requires a Windows test_stdio_server binary");
    let server = responses::start_mock_server().await;
    let command = remote_aware_stdio_server_bin()?;
    let test = test_codex()
        .with_code_mode_host_program(codex_utils_cargo_bin::cargo_bin("codex-code-mode-host")?)
        .with_config(move |config| {
            super::configure_scenario_catalog(config);
            config.tool_registry.error_on_tool_collisions = true;
            config
                .features
                .enable(Feature::NonPrefixedMcpToolNames)
                .unwrap();
            config.non_prefixed_mcp_tool_servers = Some(vec!["mcp_utils".to_string()]);
            config
                .mcp_servers
                .set(HashMap::from([(
                    "mcp_utils".to_string(),
                    serde_json::from_value(json!({
                        "command": command,
                        "environment_id": remote_aware_environment_id(),
                        "cwd": config.cwd,
                        "enabled_tools": ["echo"],
                    }))
                    .expect("MCP fixture"),
                )]))
                .expect("configure MCP server");
        })
        .with_model_info_override("gpt-6-astra", |model| {
            model.supports_search_tool = false;
            model.use_responses_lite = false;
            model
                .experimental_supported_tools
                .push("deferred_mcp_resource_tools".to_string());
        })
        .build_with_auto_env(&server)
        .await?;
    wait_for_mcp_server(&test.codex, "mcp_utils").await?;
    let mock = responses::mount_sse_sequence(
        &server,
        vec![
            responses::sse(vec![
                responses::ev_custom_tool_call(
                    "inventory",
                    "exec",
                    "text(JSON.stringify(ALL_TOOLS.map(({name}) => name)));",
                ),
                responses::ev_completed("inventory"),
            ]),
            responses::sse_completed("done"),
        ],
    )
    .await;
    test.submit_turn("Inspect available tools.").await?;

    let requests = mock.requests();
    let output = requests[1].custom_tool_call_output("inventory");
    let names = output["output"]
        .as_array()
        .expect("exec output items")
        .iter()
        .filter_map(|item| item["text"].as_str())
        .find_map(|text| serde_json::from_str::<Vec<String>>(text).ok())
        .unwrap_or_else(|| panic!("expected tool inventory: {output}"));
    assert!(
        names.iter().any(|name| name == "mcp_utils__echo"),
        "{names:?}"
    );
    for name in [
        "list_mcp_resources",
        "list_mcp_resource_templates",
        "read_mcp_resource",
    ] {
        assert!(
            names.iter().any(|entry| entry == name),
            "missing {name}: {names:?}"
        );
        assert!(!names.contains(&format!("mcp_utils__{name}")));
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn resource_helpers_across_server_changes() -> Result<()> {
    let server = responses::start_mock_server().await;
    let mcp = responses::start_mock_server().await;
    // Empty tools isolate the resource helper definitions from the separate
    // deferred and MCP type guidance when the first server comes and goes.
    let empty_server =
        AppsTestServer::mount_with_tools(&mcp, Arc::new(Mutex::new(Vec::new()))).await?;
    let test = test_codex()
        .with_config(move |config| {
            super::configure_scenario_catalog(config);
            config.features.enable(Feature::CodeModeHost).unwrap();
        })
        .with_model_info_override("gpt-6-astra", |model| {
            model
                .experimental_supported_tools
                .push("deferred_mcp_resource_tools".to_string());
            model.use_responses_lite = false;
        })
        .build_with_auto_env(&server)
        .await?;
    let script = r#"text(await tools.mcp_utils__list_mcp_resources({}));
    text(await tools.mcp_utils__list_mcp_resource_templates({}));
    try {
      await tools.mcp_utils__read_mcp_resource({ server: "missing", uri: "memo://missing" });
    } catch (error) {
      text(String(error));
    }"#;
    let mut events = Vec::new();
    for phase in ["before", "registered", "removed"] {
        events.push(responses::sse(vec![
            responses::ev_custom_tool_call(phase, "exec", script),
            responses::ev_completed(phase),
        ]));
        events.push(responses::sse_completed(&format!("{phase}-done")));
    }
    let mock = responses::mount_sse_sequence(&server, events).await;
    test.submit_turn("Inspect resources without any configured server.")
        .await?;
    let current = test.codex.config().await;
    let mut next = current.as_ref().clone();
    next.mcp_servers.set(HashMap::from([(
        "resources".to_string(),
        serde_json::from_value(json!({
            "url": format!("{}/api/codex/ps/mcp", empty_server.chatgpt_base_url),
        }))?,
    )]))?;
    assert_eq!(
        test.codex.refresh_mcp_config(current, next).await,
        ConfigRefreshOutcome::Published,
    );
    let startup = wait_for_event_match(&test.codex, |event| match event {
        EventMsg::McpStartupUpdate(update)
            if update.server == "resources"
                && !matches!(update.status, McpStartupStatus::Starting) =>
        {
            Some(update.status.clone())
        }
        _ => None,
    })
    .await;
    assert!(matches!(startup, McpStartupStatus::Ready), "{startup:?}");
    test.submit_turn("Inspect resources with one server.")
        .await?;
    let current = test.codex.config().await;
    let mut next = current.as_ref().clone();
    next.mcp_servers.set(HashMap::new())?;
    assert_eq!(
        test.codex.refresh_mcp_config(current, next).await,
        ConfigRefreshOutcome::Published,
    );
    test.submit_turn("Inspect resources after removing the last server.")
        .await?;
    let requests = mock.requests();
    let tools = requests
        .iter()
        .map(|request| request.body_json()["tools"].clone())
        .collect::<Vec<_>>();
    assert_eq!(requests.len(), 6);
    assert_eq!(tools, vec![tools[0].clone(); requests.len()]);
    for (request, phase) in
        requests
            .iter()
            .skip(1)
            .step_by(2)
            .zip(["before", "registered", "removed"])
    {
        let output = request.custom_tool_call_output(phase).to_string();
        assert!(output.contains(r#"{\"resources\":[]}"#), "{output}");
        assert!(output.contains(r#"{\"resourceTemplates\":[]}"#), "{output}");
        assert!(output.contains("unknown MCP server 'missing'"), "{output}");
    }
    test.codex.shutdown_and_wait().await?;
    Ok(())
}
