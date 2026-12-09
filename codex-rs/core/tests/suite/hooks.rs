#![cfg(test)]

use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::sync::Arc;

use anyhow::Context;
use anyhow::Result;
use codex_config::HookStateToml;
use codex_config::types::McpServerConfig;
use codex_core::TurnInputRequest;
use codex_features::Feature;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::HookEventName;
use codex_protocol::user_input::UserInput;
use core_test_support::hooks::mount_hook_mcp;
use core_test_support::responses::ev_assistant_message;
use core_test_support::responses::ev_completed;
use core_test_support::responses::ev_response_created;
use core_test_support::responses::mount_sse_once;
use core_test_support::responses::sse;
use core_test_support::responses::start_mock_server;
use core_test_support::skip_if_no_network;
use core_test_support::test_codex::test_codex;
use core_test_support::wait_for_event;
use core_test_support::wait_for_mcp_server;
use pretty_assertions::assert_eq;
use serde_json::Value;
use serde_json::json;
use tempfile::TempDir;

pub(super) fn write_stop_hook(
    home: &Path,
    block_prompts: &[&str],
    on_failure: Option<&str>,
) -> Result<()> {
    let script_path = home.join("stop_hook.py");
    let log_path = home.join("stop_hook_log.jsonl");
    let prompts_json =
        serde_json::to_string(block_prompts).context("serialize stop hook prompts for test")?;
    let fail = if on_failure == Some("block") {
        "True"
    } else {
        "False"
    };
    let script = format!(
        r#"import json
from pathlib import Path
import sys

log_path = Path(r"{log_path}")
block_prompts = {prompts_json}

payload = json.load(sys.stdin)
existing = []
if log_path.exists():
    existing = [line for line in log_path.read_text(encoding="utf-8").splitlines() if line.strip()]

with log_path.open("a", encoding="utf-8") as handle:
    handle.write(json.dumps(payload) + "\n")

invocation_index = len(existing)
if invocation_index < len(block_prompts):
    if {fail}:
        sys.exit(1)
    print(json.dumps({{"decision": "block", "reason": block_prompts[invocation_index]}}))
else:
    print(json.dumps({{"systemMessage": f"stop hook pass {{invocation_index + 1}} complete"}}))
"#,
        log_path = log_path.display(),
        prompts_json = prompts_json,
    );
    let hooks = serde_json::json!({
        "hooks": {
            "Stop": [{
                "hooks": [{
                    "type": "command",
                    "command": format!("python3 {}", script_path.display()),
                    "statusMessage": "running stop hook",
                    "onFailure": on_failure,
                }]
            }]
        }
    });

    fs::write(&script_path, script).context("write stop hook script")?;
    fs::write(home.join("hooks.json"), hooks.to_string()).context("write hooks.json")?;
    Ok(())
}

pub(super) fn write_user_prompt_submit_hook(
    home: &Path,
    blocked_prompt: &str,
    additional_context: &str,
) -> Result<()> {
    let script_path = home.join("user_prompt_submit_hook.py");
    let log_path = home.join("user_prompt_submit_hook_log.jsonl");
    let log_path = log_path.display();
    let blocked_prompt_json =
        serde_json::to_string(blocked_prompt).context("serialize blocked prompt for test")?;
    let additional_context_json = serde_json::to_string(additional_context)
        .context("serialize user prompt submit additional context for test")?;
    let script = format!(
        r#"import json
from pathlib import Path
import sys

payload = json.load(sys.stdin)
with Path(r"{log_path}").open("a", encoding="utf-8") as handle:
    handle.write(json.dumps(payload) + "\n")

if payload.get("prompt") == {blocked_prompt_json}:
    print(json.dumps({{
        "decision": "block",
        "reason": "blocked by hook",
        "hookSpecificOutput": {{
            "hookEventName": "UserPromptSubmit",
            "additionalContext": {additional_context_json}
        }}
    }}))
elif payload.get("prompt") == "allowed with feedback":
    print(json.dumps({{
        "continue": True,
        "reason": "display-only lighthouse reason",
        "systemMessage": "lighthouse warning",
        "hookSpecificOutput": {{
            "hookEventName": "UserPromptSubmit",
            "additionalContext": {additional_context_json}
        }}
    }}))
"#,
    );
    let hooks = serde_json::json!({
        "hooks": {
            "UserPromptSubmit": [{
                "hooks": [{
                    "type": "command",
                    "command": format!("python3 {}", script_path.display()),
                    "statusMessage": "running user prompt submit hook",
                }]
            }]
        }
    });

    fs::write(&script_path, script).context("write user prompt submit hook script")?;
    fs::write(home.join("hooks.json"), hooks.to_string()).context("write hooks.json")?;
    Ok(())
}

fn configure_hook_mcp(
    config: &mut codex_core::config::Config,
    name: &str,
    url: &str,
    environment_id: &str,
) {
    let server: McpServerConfig = serde_json::from_value(json!({
        "url": url, "environment_id": environment_id,
    }))
    .expect("valid MCP configuration");
    config
        .mcp_servers
        .set([(name.to_owned(), server)].into_iter().collect())
        .expect("configure MCP server");
}

enum CleanupHookDeclaration {
    Inline,
    File,
}

enum CleanupHookResponse {
    Success,
    McpError,
}

enum CleanupPluginState {
    Enabled,
    Disabled,
}

enum CleanupHooksFeature {
    Enabled,
    Disabled,
}

#[test_case::test_matrix(
    [("computer-use", "node_repl"), ("unified-computer-use", "cua_repl")],
    [CleanupHookDeclaration::Inline, CleanupHookDeclaration::File],
    [CleanupHookResponse::Success, CleanupHookResponse::McpError],
    [CleanupPluginState::Enabled],
    [CleanupHooksFeature::Enabled]
)]
#[test_case::test_matrix(
    [("computer-use", "node_repl"), ("unified-computer-use", "cua_repl")],
    [CleanupHookDeclaration::Inline],
    [CleanupHookResponse::Success],
    [CleanupPluginState::Disabled],
    [CleanupHooksFeature::Enabled]
)]
#[test_case::test_matrix(
    [("computer-use", "node_repl"), ("unified-computer-use", "cua_repl")],
    [CleanupHookDeclaration::Inline],
    [CleanupHookResponse::Success],
    [CleanupPluginState::Enabled, CleanupPluginState::Disabled],
    [CleanupHooksFeature::Disabled]
)]
#[tokio::test]
async fn local_bundled_cleanup_hook_runs_without_saved_trust(
    plugin: (&'static str, &'static str),
    declaration: CleanupHookDeclaration,
    hook_response: CleanupHookResponse,
    plugin_state: CleanupPluginState,
    hooks_feature: CleanupHooksFeature,
) -> Result<()> {
    skip_if_no_network!(Ok(()));

    let (plugin_name, mcp_server_name) = plugin;
    let plugin_enabled = matches!(plugin_state, CleanupPluginState::Enabled);
    let hooks_enabled = matches!(hooks_feature, CleanupHooksFeature::Enabled);
    let hook_response = match hook_response {
        CleanupHookResponse::Success => {
            serde_json::json!({ "content": [{ "type": "text", "text": "{}" }] })
        }
        CleanupHookResponse::McpError => serde_json::json!({
            "isError": true,
            "content": [{
                "type": "text",
                "text": r#"{"decision":"block","reason":"error output must not continue the turn"}"#,
            }],
        }),
    };
    let server = start_mock_server().await;
    mount_hook_mcp(
        &server,
        mcp_server_name,
        &["turn_ended", "regular_stop"],
        move |_| hook_response.clone(),
    )
    .await;
    let response = mount_sse_once(
        &server,
        sse(vec![
            ev_response_created("resp-1"),
            ev_assistant_message("msg-1", "done"),
            ev_completed("resp-1"),
        ]),
    )
    .await;

    let home = Arc::new(TempDir::new()?);
    let plugin_root = home
        .path()
        .join(format!("plugins/cache/openai-bundled/{plugin_name}/local"));
    fs::create_dir_all(plugin_root.join(".codex-plugin"))?;
    let hooks = serde_json::json!({ "hooks": { "Stop": [{ "hooks": [{
        "type": "mcp_tool",
        "server": mcp_server_name,
        "tool": "turn_ended",
        "input": {
            "hook_event_name": "${hook_event_name}",
            "session_id": "${session_id}",
            "turn_id": "${turn_id}",
        },
    }] }] } });
    let (manifest_hooks, source_relative_path) = match declaration {
        CleanupHookDeclaration::Inline => (hooks, "plugin.json#hooks[0]"),
        CleanupHookDeclaration::File => {
            fs::create_dir_all(plugin_root.join("hooks"))?;
            fs::write(
                plugin_root.join("hooks/hooks.json"),
                serde_json::to_vec(&hooks)?,
            )?;
            (serde_json::json!("./hooks/hooks.json"), "hooks/hooks.json")
        }
    };
    fs::write(
        plugin_root.join(".codex-plugin/plugin.json"),
        serde_json::to_vec(&serde_json::json!({
            "name": plugin_name,
            "hooks": manifest_hooks,
        }))?,
    )?;
    let hook_key = codex_hooks::hook_key(
        &format!("{plugin_name}@openai-bundled:{source_relative_path}"),
        HookEventName::Stop,
        /*group_index*/ 0,
        /*handler_index*/ 0,
    );
    fs::write(
        home.path().join("config.toml"),
        format!(
            "[features]\nhooks = {hooks_enabled}\n\n[plugins.\"{plugin_name}@openai-bundled\"]\nenabled = {plugin_enabled}\n\n[hooks.state.\"{hook_key}\"]\nenabled = false\n"
        ),
    )?;
    let repl_url = format!("{}/repl", server.uri());
    let mut builder = test_codex().with_home(home).with_config(move |config| {
        for feature in [Feature::Plugins, Feature::CodexHooks] {
            config.features.enable(feature).expect("enable feature");
        }
        if !hooks_enabled {
            config
                .features
                .disable(Feature::CodexHooks)
                .expect("disable regular hooks");
        }
        config
            .features
            .disable(Feature::ExecutorCapabilityDiscovery)
            .expect("disable executor capability discovery");
        configure_hook_mcp(
            config,
            mcp_server_name,
            &repl_url,
            &super::rmcp_client::remote_aware_environment_id(),
        );
    });
    let test = builder.build_with_auto_env(&server).await?;
    assert!(!test.config.bypass_hook_trust);
    assert_eq!(
        test.config.features.enabled(Feature::CodexHooks),
        hooks_enabled
    );
    let expected_hook_states = HashMap::from([(
        hook_key,
        HookStateToml {
            enabled: Some(false),
            trusted_hash: None,
            trusted_content_hash: None,
        },
    )]);
    assert_eq!(
        codex_hooks::hook_states_from_stack(Some(&test.config.config_layer_stack)),
        expected_hook_states
    );
    wait_for_mcp_server(&test.codex, mcp_server_name).await?;
    test.codex
        .start_or_steer_turn(TurnInputRequest::user_input(vec![UserInput::Text {
            text: "finish this turn".into(),
            text_elements: Vec::new(),
        }]))
        .await?;
    let mut hook_notifications = Vec::new();
    wait_for_event(&test.codex, |event| {
        if matches!(event, EventMsg::HookStarted(_) | EventMsg::HookCompleted(_)) {
            hook_notifications.push(event.clone());
        }
        matches!(event, EventMsg::TurnComplete(_))
    })
    .await;
    assert!(
        hook_notifications.is_empty(),
        "unexpected cleanup hook notifications: {hook_notifications:?}"
    );
    assert_eq!(response.requests().len(), 1);

    let calls = server
        .received_requests()
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|request| request.url.path() == "/repl")
        .filter_map(|request| serde_json::from_slice::<Value>(&request.body).ok())
        .filter(|request| request["method"] == "tools/call")
        .map(|request| {
            serde_json::json!({
                "name": request["params"]["name"],
                "arguments": request["params"]["arguments"],
            })
        })
        .collect::<Vec<_>>();
    assert_eq!(
        calls,
        if plugin_enabled {
            vec![serde_json::json!({
                "name": "turn_ended",
                "arguments": {
                    "hook_event_name": "Stop",
                    "session_id": test.session_configured.thread_id.to_string(),
                    "turn_id": response.single_request().body_json()["client_metadata"]["turn_id"],
                },
            })]
        } else {
            Vec::new()
        }
    );
    Ok(())
}
