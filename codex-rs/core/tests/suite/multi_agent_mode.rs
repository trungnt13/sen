use anyhow::Result;
use codex_core::TurnInputRequest;
use codex_core::config::Config;
use codex_features::Feature;
use codex_protocol::openai_models::ModelInfo;
use codex_protocol::openai_models::MultiAgentMessages;
use codex_protocol::openai_models::MultiAgentRoleMessages;
use codex_protocol::openai_models::ReasoningEffort;
use codex_protocol::openai_models::ReasoningEffortPreset;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::ThreadSettingsOverrides;
use codex_protocol::user_input::UserInput;
use core_test_support::responses::ev_completed;
use core_test_support::responses::ev_response_created;
use core_test_support::responses::mount_sse_once;
use core_test_support::responses::mount_sse_sequence;
use core_test_support::responses::sse;
use core_test_support::responses::start_mock_server;
use core_test_support::skip_if_no_network;
use core_test_support::test_codex::test_codex;
use core_test_support::wait_for_event;
use pretty_assertions::assert_eq;

const FIRST_MODEL_ROOT_ROLE_TEXT: &str = "First model root role.";
const SECOND_MODEL_ROOT_ROLE_TEXT: &str = "Second model root role.";
const ROOT_USAGE_HINT_TEXT: &str = "Root usage hint.";

fn add_ultra_reasoning(model_info: &mut ModelInfo) {
    model_info
        .supported_reasoning_levels
        .push(ReasoningEffortPreset {
            effort: ReasoningEffort::Ultra,
            description: "Ultra".to_string(),
        });
}

fn configure_multi_agent_v2(config: &mut Config) {
    config
        .features
        .enable(Feature::MultiAgentV2)
        .expect("test config should allow feature update");
}

fn configure_ultra(config: &mut Config) {
    configure_multi_agent_v2(config);
    config.model_reasoning_effort = Some(ReasoningEffort::Ultra);
}

async fn submit_turn(
    codex: &codex_core::CodexThread,
    prompt: &str,
    effort: Option<ReasoningEffort>,
) -> Result<()> {
    codex
        .start_or_steer_turn(
            TurnInputRequest::user_input(vec![UserInput::Text {
                text: prompt.to_string(),
                text_elements: Vec::new(),
            }])
            .with_thread_settings(ThreadSettingsOverrides {
                effort: effort.map(Some),
                ..Default::default()
            }),
        )
        .await?;
    wait_for_event(codex, |event| matches!(event, EventMsg::TurnComplete(_))).await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ultra_reasoning_uses_highest_non_ultra_with_multi_agent_v2() -> Result<()> {
    skip_if_no_network!(Ok(()));

    let server = start_mock_server().await;
    let response = mount_sse_once(
        &server,
        sse(vec![ev_response_created("resp-1"), ev_completed("resp-1")]),
    )
    .await;
    let test = test_codex()
        .with_model_info_override("gpt-5.4", add_ultra_reasoning)
        .with_config(configure_ultra)
        .build(&server)
        .await?;

    submit_turn(&test.codex, "hello", /*effort*/ None).await?;

    let request = response.single_request();
    assert_eq!(
        request.body_json()["reasoning"]["effort"].as_str(),
        Some("xhigh")
    );

    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn model_switch_refreshes_catalog_role() -> Result<()> {
    skip_if_no_network!(Ok(()));

    let server = start_mock_server().await;
    let responses = mount_sse_sequence(
        &server,
        (1..=2)
            .map(|index| {
                sse(vec![
                    ev_response_created(&format!("resp-{index}")),
                    ev_completed(&format!("resp-{index}")),
                ])
            })
            .collect(),
    )
    .await;
    let test = test_codex()
        .with_model_info_override("gpt-5.2", |model_info| {
            model_info.multi_agent_tools_in_code_mode = Some(false);
            model_info
                .model_messages
                .as_mut()
                .expect("model messages")
                .multi_agent = Some(MultiAgentMessages {
                role: Some(MultiAgentRoleMessages {
                    root: Some(SECOND_MODEL_ROOT_ROLE_TEXT.into()),
                    subagent: None,
                }),
                mode: None,
            });
        })
        .with_model_info_override("gpt-5.4", |model_info| {
            model_info.multi_agent_tools_in_code_mode = Some(true);
            model_info
                .model_messages
                .as_mut()
                .expect("model messages")
                .multi_agent = Some(MultiAgentMessages {
                role: Some(MultiAgentRoleMessages {
                    root: Some(FIRST_MODEL_ROOT_ROLE_TEXT.into()),
                    subagent: None,
                }),
                mode: None,
            });
        })
        .with_config(configure_multi_agent_v2)
        .build_with_auto_env(&server)
        .await?;
    submit_turn(&test.codex, "first model", /*effort*/ None).await?;
    core_test_support::submit_thread_settings(
        &test.codex,
        ThreadSettingsOverrides {
            model: Some("gpt-5.2".to_string()),
            ..Default::default()
        },
    )
    .await?;
    submit_turn(&test.codex, "second model", /*effort*/ None).await?;

    let requests = responses.requests();
    let developer_messages = requests[1].message_input_text_groups("developer");
    let [first_role_position, second_role_position] =
        [FIRST_MODEL_ROOT_ROLE_TEXT, SECOND_MODEL_ROOT_ROLE_TEXT].map(|role| {
            developer_messages
                .iter()
                .position(|group| {
                    matches!(
                        group.as_slice(),
                        [text] if text.starts_with("<multi_agent_role>")
                            && text.ends_with("</multi_agent_role>")
                            && text.contains(role)
                    )
                })
                .expect("catalog root role should be a standalone marked developer message")
        });
    let warning = "only as direct tool calls";
    assert!(!developer_messages[first_role_position][0].contains(warning));
    assert!(developer_messages[second_role_position][0].contains(warning));
    assert!(
        first_role_position < second_role_position,
        "catalog root roles should be appended in order: {developer_messages:?}"
    );

    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_effort_change_does_not_reappend_usage_hint() -> Result<()> {
    skip_if_no_network!(Ok(()));

    let server = start_mock_server().await;
    let responses = mount_sse_sequence(
        &server,
        (1..=2)
            .map(|index| {
                sse(vec![
                    ev_response_created(&format!("resp-{index}")),
                    ev_completed(&format!("resp-{index}")),
                ])
            })
            .collect(),
    )
    .await;
    let test = test_codex()
        .with_model_info_override("gpt-5.4", add_ultra_reasoning)
        .with_config(|config| {
            configure_ultra(config);
            config.multi_agent_v2.root_agent_usage_hint_text =
                Some(ROOT_USAGE_HINT_TEXT.to_string());
        })
        .build_with_auto_env(&server)
        .await?;
    submit_turn(&test.codex, "initial effort", /*effort*/ None).await?;
    submit_turn(&test.codex, "changed effort", Some(ReasoningEffort::High)).await?;

    let requests = responses.requests();
    for request in &requests {
        assert_eq!(
            request
                .message_input_texts("developer")
                .iter()
                .filter(|text| text.contains(ROOT_USAGE_HINT_TEXT))
                .count(),
            1
        );
    }

    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cold_resume_can_select_non_ultra_reasoning() -> Result<()> {
    skip_if_no_network!(Ok(()));

    let server = start_mock_server().await;
    let responses = mount_sse_sequence(
        &server,
        (1..=2)
            .map(|index| {
                sse(vec![
                    ev_response_created(&format!("resp-{index}")),
                    ev_completed(&format!("resp-{index}")),
                ])
            })
            .collect(),
    )
    .await;
    let initial = test_codex()
        .with_model_info_override("gpt-5.4", add_ultra_reasoning)
        .with_config(configure_ultra)
        .build(&server)
        .await?;

    submit_turn(&initial.codex, "before resume", /*effort*/ None).await?;

    let mut resume_builder = test_codex()
        .with_model_info_override("gpt-5.4", add_ultra_reasoning)
        .with_config(configure_ultra);
    let resumed = resume_builder.restart(&server, &initial).await?;
    drop(initial);
    submit_turn(&resumed.codex, "after resume", Some(ReasoningEffort::High)).await?;

    let requests = responses.requests();
    assert_eq!(
        (
            requests[0].body_json()["reasoning"]["effort"]
                .as_str()
                .map(str::to_string),
            requests[1].body_json()["reasoning"]["effort"]
                .as_str()
                .map(str::to_string),
        ),
        (Some("xhigh".to_string()), Some("high".to_string()))
    );

    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ultra_without_multi_agent_v2_uses_highest_non_ultra() -> Result<()> {
    skip_if_no_network!(Ok(()));

    let server = start_mock_server().await;
    let response = mount_sse_once(
        &server,
        sse(vec![ev_response_created("resp-1"), ev_completed("resp-1")]),
    )
    .await;
    let test = test_codex()
        .with_model_info_override("gpt-5.4", add_ultra_reasoning)
        .with_config(|config| {
            config.model_reasoning_effort = Some(ReasoningEffort::Ultra);
        })
        .build(&server)
        .await?;

    submit_turn(&test.codex, "hello", /*effort*/ None).await?;

    let request = response.single_request();
    assert_eq!(
        request.body_json()["reasoning"]["effort"].as_str(),
        Some("xhigh")
    );

    Ok(())
}
