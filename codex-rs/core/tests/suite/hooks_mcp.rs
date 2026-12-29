use codex_mcp::McpServerKey;
use std::fs;
use std::time::Duration;

use anyhow::Result;
use codex_config::McpStartupReadiness;
use codex_config::types::AppToolApproval;
use codex_config::types::McpServerConfig;
use codex_config::types::McpServerTransportConfig;
use codex_core::StartThreadOptions;
use codex_core::TurnInputRequest;
use codex_core::config::Config;
use codex_features::Feature;
use codex_otel::HOOK_RUN_METRIC;
use codex_otel::MetricsClient;
use codex_otel::MetricsConfig;
use codex_protocol::mcp::McpServerConnectionStatus;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::SessionSource;
use codex_protocol::protocol::SubAgentSource;
use codex_protocol::user_input::UserInput;
use codex_utils_path_uri::LegacyAppPathString;
use core_test_support::responses::ev_assistant_message;
use core_test_support::responses::ev_completed;
use core_test_support::responses::ev_response_created;
use core_test_support::responses::mount_sse_once;
use core_test_support::responses::sse;
use core_test_support::responses::start_mock_server;
use core_test_support::skip_if_no_network;
use core_test_support::stdio_server_bin;
use core_test_support::test_codex::test_codex;
use core_test_support::wait_for_event;
use core_test_support::wait_for_event_match;
use opentelemetry_sdk::metrics::InMemoryMetricExporter;
use opentelemetry_sdk::metrics::data::AggregatedMetrics;
use opentelemetry_sdk::metrics::data::MetricData;
use opentelemetry_sdk::metrics::data::ScopeMetrics;
use pretty_assertions::assert_eq;
use serde_json::json;

fn insert_rmcp_test_server(
    config: &mut Config,
    name: &str,
    command: String,
    startup_readiness: McpStartupReadiness,
) {
    let mut servers = config.mcp_servers.get().clone();
    servers.insert(
        name.to_string(),
        McpServerConfig {
            auth: Default::default(),
            transport: McpServerTransportConfig::Stdio {
                command,
                args: Vec::new(),
                env: None,
                env_vars: Vec::new(),
                cwd: Some(LegacyAppPathString::from_path(config.cwd.as_path())),
            },
            environment_id: codex_config::DEFAULT_MCP_SERVER_ENVIRONMENT_ID.to_string(),
            enabled: true,
            required: false,
            startup_readiness,
            supports_parallel_tool_calls: false,
            tool_input_schema_max_bytes: None,
            omit_tools_from: None,
            disabled_reason: None,
            upstream_url: None,
            startup_timeout_sec: Some(Duration::from_secs(10)),
            tool_timeout_sec: None,
            default_tools_approval_mode: Some(AppToolApproval::Prompt),
            enabled_tools: None,
            disabled_tools: None,
            scopes: None,
            oauth: None,
            oauth_resource: None,
            tools: Default::default(),
        },
    );
    config
        .mcp_servers
        .set(servers)
        .expect("test mcp servers should accept any configuration");
}

#[test_case::test_case(McpStartupReadiness::Connection, "browser", "node_repl"; "connection")]
#[test_case::test_case(McpStartupReadiness::Catalog, "unified-computer-use", "cua_repl"; "catalog")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bundled_cleanup_leaves_unused_cached_repl_dormant(
    startup_readiness: McpStartupReadiness,
    plugin: &'static str,
    repl: &'static str,
) -> Result<()> {
    skip_if_no_network!(Ok(()));

    let server = start_mock_server().await;
    let response = mount_sse_once(
        &server,
        sse(vec![
            ev_response_created("resp-1"),
            ev_assistant_message("msg-1", "done"),
            ev_completed("resp-1"),
        ]),
    )
    .await;
    let rmcp_test_server_bin = stdio_server_bin()?;
    let test = test_codex()
        .with_model_info_override("gpt-5.5", |model| model.use_responses_lite = true)
        .with_pre_build_hook(move |home| {
            let manifest_dir = home.join(format!(
                "plugins/cache/openai-bundled/{plugin}/local/.codex-plugin"
            ));
            fs::create_dir_all(&manifest_dir).expect("create bundled plugin fixture");
            let manifest = json!({
                "name": plugin,
                "hooks": {"hooks": {"SubagentStop": [{"hooks": [{
                    "type": "mcp_tool",
                    "server": repl,
                    "tool": "turn_ended",
                }]}]}},
            });
            fs::write(manifest_dir.join("plugin.json"), manifest.to_string())
                .expect("write bundled cleanup hook");
            fs::write(
                home.join("config.toml"),
                format!(
                    "[subagent_tools]\nplugins = true\n[plugins.\"{plugin}@openai-bundled\"]\nenabled = true\n"
                ),
            )
            .expect("enable bundled plugin fixture");
        })
        .with_config(move |config| {
            config
                .features
                .disable(Feature::McpConnectionSharing)
                .expect("use a cacheable legacy catalog");
            config
                .features
                .enable(Feature::Plugins)
                .expect("enable plugins");
            config
                .features
                .disable(Feature::ExecutorCapabilityDiscovery)
                .expect("use legacy MCP for the local fixtures");
            insert_rmcp_test_server(config, repl, rmcp_test_server_bin, startup_readiness);
        })
        .build(&server)
        .await?;
    let startup = wait_for_event_match(&test.codex, |event| match event {
        EventMsg::McpStartupComplete(summary) => Some(summary.clone()),
        _ => None,
    })
    .await;
    assert!(
        startup.ready.iter().any(|ready| ready == repl),
        "expected {repl} to be ready: {startup:?}",
    );

    let metrics = MetricsClient::new(
        MetricsConfig::in_memory(
            "test",
            "bundled-cleanup",
            env!("CARGO_PKG_VERSION"),
            InMemoryMetricExporter::default(),
        )
        .with_runtime_reader(),
    )?;
    let mut options = StartThreadOptions {
        session_source: Some(SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
            parent_thread_id: test.session_configured.thread_id,
            depth: 1,
            agent_path: None,
            agent_nickname: None,
            agent_role: None,
        })),
        ..test.start_thread_options().await
    };
    options.thread_extension_init.insert(metrics.clone());
    let subagent = test.thread_manager.start_thread(options).await?;
    wait_for_event(&subagent.thread, |event| {
        matches!(event, EventMsg::McpStartupComplete(_))
    })
    .await;
    let (mcp_config, _) = subagent
        .thread
        .current_mcp_config_and_runtime_context()
        .await;
    let repl_key = McpServerKey::unscoped(repl);
    let statuses = subagent.thread.mcp_connection_statuses(&mcp_config).await;
    assert_eq!(
        statuses.get(&repl_key),
        Some(&McpServerConnectionStatus::NotStarted),
    );
    subagent
        .thread
        .start_or_steer_turn(TurnInputRequest::user_input(vec![UserInput::Text {
            text: "finish the turn".to_string(),
            text_elements: Vec::new(),
        }]))
        .await?;
    core_test_support::wait_for_successful_turn(&subagent.thread).await;
    // Built-in cleanup records its completion without emitting a hook event.
    let snapshot = metrics.snapshot()?;
    let counter = snapshot
        .scope_metrics()
        .flat_map(ScopeMetrics::metrics)
        .find(|metric| metric.name() == HOOK_RUN_METRIC)
        .expect("bundled cleanup counter");
    let AggregatedMetrics::U64(MetricData::Sum(sum)) = counter.data() else {
        panic!("expected hook run counter");
    };
    let points = sum.data_points().collect::<Vec<_>>();
    assert_eq!(points.len(), 1);
    assert_eq!(points[0].value(), 1);
    let attributes = points[0]
        .attributes()
        .map(|attribute| (attribute.key.as_str(), attribute.value.as_str().to_string()))
        .collect::<std::collections::BTreeMap<_, _>>();
    assert_eq!(attributes["hook_name"], "SubagentStop");
    assert_eq!(attributes["status"], "completed");

    assert_eq!(
        subagent
            .thread
            .mcp_connection_statuses(&mcp_config)
            .await
            .get(&repl_key),
        Some(&McpServerConnectionStatus::NotStarted),
        "bundled cleanup must leave an unused cached REPL dormant",
    );
    response.single_request();
    subagent.thread.shutdown_and_wait().await?;
    metrics.shutdown()?;

    Ok(())
}
