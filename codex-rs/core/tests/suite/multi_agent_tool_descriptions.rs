//! Verifies V2 catalog tool messages do not change V1 tools.

use anyhow::Result;
use codex_core::config::AgentRoleConfig;
use codex_features::Feature;
use codex_protocol::openai_models::ToolMessages;
use codex_protocol::protocol::MultiAgentVersion;
use core_test_support::responses::mount_sse_sequence;
use core_test_support::responses::sse_completed;
use core_test_support::responses::start_mock_server;
use core_test_support::skip_if_no_network;
use core_test_support::test_codex::test_codex;
use pretty_assertions::assert_eq;
use serde_json::Value;
use serde_json::json;
use test_case::test_case;

const TOOL_NAMES: [&str; 6] = [
    "spawn_agent",
    "send_message",
    "followup_task",
    "wait_agent",
    "interrupt_agent",
    "list_agents",
];

const CATALOG_PARAMETERS: &str = r#"{
    "type": "object",
    "title": "Catalog parameters",
    "properties": {
        "catalog_limit": {"type": "integer", "description": "Catalog limit."},
        "message": {"type": "string", "description": "Catalog message.", "encrypted": true}
    },
    "required": ["catalog_limit"],
    "additionalProperties": false,
    "$defs": {"unused": {"type": "string"}}
}"#;

fn all_tool_messages(message: Value) -> Value {
    json!({
        "multi_agent": TOOL_NAMES
            .map(|name| {
                let mut message = message.clone();
                if let Some(description) = message["description"].as_str() {
                    message["description"] = json!(description.replace("TOOL_NAME", name));
                }
                (name.to_string(), message)
            })
            .into_iter()
            .collect::<serde_json::Map<String, Value>>()
    })
}

#[test_case(all_tool_messages(json!({"description": "Catalog TOOL_NAME description."})); "v1_unchanged")]
#[test_case(all_tool_messages(json!({"parameters": CATALOG_PARAMETERS})); "v1_parameters_unchanged")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn multi_agent_catalog_messages_change_only_selected_tool_fields(
    tool_messages: Value,
) -> Result<()> {
    skip_if_no_network!(Ok(()));

    let server = start_mock_server().await;
    let response = mount_sse_sequence(
        &server,
        vec![sse_completed("resp-default"), sse_completed("resp-catalog")],
    )
    .await;
    for messages in [
        None,
        serde_json::from_value::<Option<ToolMessages>>(tool_messages.clone())?,
    ] {
        let test = test_codex()
            .with_model_info_override("gpt-5.2", move |model| {
                model.multi_agent_version = Some(MultiAgentVersion::V1);
                model.model_messages.as_mut().expect("model messages").tools = messages;
            })
            .with_config(move |config| {
                config.features.enable(Feature::Collab).expect("enable V1");
                config
                    .features
                    .disable(Feature::MultiAgentV2)
                    .expect("disable V2");
                config.multi_agent_v2.tool_namespace = Some("delegation".to_string());
                config.multi_agent_v2.hide_spawn_agent_metadata = false;
                config.multi_agent_v2.expose_spawn_agent_model_overrides = true;
                config.multi_agent_v2.usage_hint_text = Some("Local delegation hint.".to_string());
                config.agent_roles.insert(
                    "researcher".to_string(),
                    AgentRoleConfig {
                        description: Some("Research the assigned question.".to_string()),
                        config_file: None,
                        nickname_candidates: None,
                        fork_turns: None,
                        include_parent_user_messages: None,
                    },
                );
            })
            .build_with_auto_env(&server)
            .await?;
        test.submit_turn("Inspect the available tools.").await?;
    }

    let requests = response.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(
        requests[1].body_json()["tools"],
        requests[0].body_json()["tools"]
    );
    Ok(())
}
