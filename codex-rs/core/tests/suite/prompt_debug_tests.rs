use std::sync::Arc;

use anyhow::Result;
use codex_core::build_prompt_input;
use codex_core::build_prompt_request_from_thread;
use codex_core::config::ConfigBuilder;
use codex_core::config::ConfigOverrides;
use codex_extension_api::ContextContributor;
use codex_extension_api::ExtensionFuture;
use codex_extension_api::ExtensionRegistryBuilder;
use codex_extension_api::RenderedWorldStateFragment;
use codex_extension_api::WorldStateContributionInput;
use codex_extension_api::WorldStateSectionContribution;
use codex_extension_api::input_text;
use codex_features::Feature;
use codex_home::CodexHomeUserInstructionsProvider;
use codex_protocol::models::ContentItem;
use codex_protocol::models::ResponseItem;
use codex_protocol::openai_models::ReasoningEffort;
use codex_protocol::user_input::UserInput;
use core_test_support::responses::received_responses_requests;
use core_test_support::responses::start_mock_server;
use core_test_support::responses::strip_metadata;
use core_test_support::responses::strip_response_item_id;
use core_test_support::responses::user_message_item;
use core_test_support::skip_if_no_network;
use core_test_support::test_codex::test_codex;
use pretty_assertions::assert_eq;
use serde_json::json;
use tempfile::TempDir;

const TEST_INSTRUCTIONS: &str = "Global test instructions";
const STEP_REMINDER: &str = "Fresh step reminder";

struct StepReminder;

impl ContextContributor for StepReminder {
    fn contribute_world_state<'a>(
        &'a self,
        _input: WorldStateContributionInput<'a>,
    ) -> ExtensionFuture<'a, Vec<WorldStateSectionContribution>> {
        Box::pin(async {
            vec![
                WorldStateSectionContribution::new("step_reminder", |_| {
                    let reminder = RenderedWorldStateFragment::new(
                        "developer",
                        ("", ""),
                        input_text(STEP_REMINDER),
                    );
                    (None, Some(reminder))
                })
                .without_full_context(),
            ]
        })
    }
}

#[tokio::test]
async fn build_prompt_input_includes_context_and_user_message() -> Result<()> {
    let codex_home = TempDir::new()?;
    let cwd = TempDir::new()?;
    std::fs::write(codex_home.path().join("AGENTS.md"), TEST_INSTRUCTIONS)?;
    let config = ConfigBuilder::default()
        .codex_home(codex_home.path().to_path_buf())
        .harness_overrides(ConfigOverrides {
            cwd: Some(cwd.path().to_path_buf()),
            codex_self_exe: Some(std::env::current_exe()?),
            ..ConfigOverrides::default()
        })
        .build()
        .await?;
    let user_instructions_provider = Arc::new(CodexHomeUserInstructionsProvider::new(
        config.codex_home.clone(),
    ));
    let mut extensions = ExtensionRegistryBuilder::new();
    extensions.prompt_contributor(Arc::new(StepReminder));
    let input = build_prompt_input(
        config,
        vec![UserInput::Text {
            text: "hello from debug prompt".to_string(),
            text_elements: Vec::new(),
        }],
        /*state_db*/ None,
        Arc::new(extensions.build()),
        user_instructions_provider.clone(),
    )
    .await?;

    let [initial_context @ .., user_message, reminder] = input.as_slice() else {
        panic!("expected user input followed by step context");
    };
    assert_eq!(
        strip_response_item_id(strip_metadata(user_message.clone())),
        user_message_item("hello from debug prompt")
    );
    assert!(
        matches!(reminder, ResponseItem::Message { role, content, .. }
        if role == "developer" && content.as_slice() == &[input_text(STEP_REMINDER)])
    );
    let contains_text = |item: &ResponseItem, needle: &str| {
        let ResponseItem::Message { content, .. } = item else {
            return false;
        };

        content.iter().any(|content_item| {
            let (ContentItem::InputText { text } | ContentItem::OutputText { text, .. }) =
                content_item
            else {
                return false;
            };
            text.contains(needle)
        })
    };
    assert!(
        initial_context
            .iter()
            .any(|item| contains_text(item, TEST_INSTRUCTIONS))
    );
    assert!(
        !initial_context
            .iter()
            .any(|item| contains_text(item, STEP_REMINDER))
    );

    skip_if_no_network!(Ok(()));
    let server = start_mock_server().await;
    for (use_responses_lite, incremental_tools) in
        [(false, false), (false, true), (true, false), (true, true)]
    {
        let test = test_codex()
            .with_model("gpt-5.5")
            .with_model_info_override("gpt-5.5", move |model| {
                model.use_responses_lite = use_responses_lite;
            })
            .with_user_instructions_provider(user_instructions_provider.clone())
            .with_config(move |config| {
                config.base_instructions = Some("Audit base instructions".to_string());
                config.model_reasoning_effort = Some(ReasoningEffort::High);
                config
                    .features
                    .set_enabled(Feature::IncrementalTools, incremental_tools)
                    .expect("test config should allow incremental tools override");
            })
            .build_with_auto_env(&server)
            .await?;
        let schema = json!({
            "type": "object",
            "properties": {"answer": {"type": "string"}},
            "required": ["answer"],
            "additionalProperties": false,
        });
        let audit = build_prompt_request_from_thread(
            &test.codex,
            vec![UserInput::Text {
                text: "hello from debug prompt".to_string(),
                text_elements: Vec::new(),
            }],
            Some(schema.clone()),
        )
        .await?;
        let audit_json = serde_json::to_value(audit)?;
        assert_eq!(audit_json["responses_lite"], use_responses_lite);
        assert_eq!(
            audit_json["base_instructions"]["text"],
            "Audit base instructions"
        );
        let request = &audit_json["request"];
        assert_eq!(request["model"], "gpt-5.5");
        assert_eq!(request["reasoning"]["effort"], "high");
        assert_eq!(
            request["text"]["format"],
            json!({
                "type": "json_schema",
                "name": "codex_output_schema",
                "strict": true,
                "schema": schema,
            })
        );
        let request_input = request["input"].as_array().expect("request input");
        let user_message = request_input.last().expect("user message");
        assert_eq!(user_message["role"], "user");
        assert_eq!(
            user_message["content"],
            json!([{"type": "input_text", "text": "hello from debug prompt"}])
        );
        assert!(request_input[..request_input.len() - 1].iter().any(|item| {
            item["role"] == "user"
                && item["content"].as_array().is_some_and(|content| {
                    content.iter().any(|part| {
                        part["text"]
                            .as_str()
                            .is_some_and(|text| text.contains(TEST_INSTRUCTIONS))
                    })
                })
        }));
        assert!(request.get("instructions").is_none());
        assert_eq!(
            request_input
                .iter()
                .enumerate()
                .flat_map(|(index, item)| {
                    item["content"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .enumerate()
                        .filter(|(_, part)| part["text"] == "Audit base instructions")
                        .map(move |(part_index, _)| (index, part_index, &item["role"]))
                })
                .collect::<Vec<_>>(),
            vec![(usize::from(use_responses_lite), 0, &json!("developer"))]
        );
        let tools = if use_responses_lite {
            assert!(request.get("tools").is_none());
            assert_eq!(
                request_input
                    .iter()
                    .enumerate()
                    .filter(|(_, item)| item["type"] == "additional_tools")
                    .map(|(index, _)| index)
                    .collect::<Vec<_>>(),
                vec![0]
            );
            assert_eq!(request_input[0]["role"], "developer");
            &request_input[0]["tools"]
        } else {
            assert!(
                request_input
                    .iter()
                    .all(|item| item["type"] != "additional_tools")
            );
            &request["tools"]
        };
        let tools = tools.as_array().expect("full tool definitions");
        let exec = tools
            .iter()
            .flat_map(|tool| {
                tool["tools"]
                    .as_array()
                    .map_or_else(|| std::slice::from_ref(tool), Vec::as_slice)
            })
            .find(|tool| tool["name"] == "exec")
            .unwrap_or_else(|| panic!("expected exec definition in {tools:?}"));
        assert_eq!(exec["type"], "custom");
        let description = exec["description"].as_str().expect("tool description");
        assert!(description.contains("exec_command("), "{description}");
        assert!(
            description.contains("cmd: string") || description.contains("exec_command({cmd,"),
            "{description}"
        );
        test.codex.shutdown_and_wait().await?;
    }
    assert!(received_responses_requests(&server).await.is_empty());
    Ok(())
}
