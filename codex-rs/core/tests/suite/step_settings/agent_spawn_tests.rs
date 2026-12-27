//! Children inherit captured model settings and persistent environment attachments.

use super::*;
use codex_exec_server::CreateDirectoryOptions;
use codex_protocol::protocol::EnvironmentConfigState;
use codex_protocol::turn_input::InjectedResponseItem;
use core_test_support::enable_optional_agent_tools;
use core_test_support::test_codex::environment_config_for_selection;
use pretty_assertions::assert_eq;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spawn_inherits_captured_settings_after_a_turn_update() -> Result<()> {
    skip_if_no_network!(Ok(()));

    let server = start_mock_server().await;
    let mut spawn_arguments = json!({ "message": "Complete the delegated task." });
    spawn_arguments["task_name"] = json!("worker");
    spawn_arguments["fork_turns"] = json!("none");
    spawn_arguments["agent_type"] = json!("default");
    let namespace = "agents";
    let response_mock = mount_sse_sequence(
        &server,
        vec![
            paused_response("resp-original", "pause-before-spawn"),
            sse(vec![
                ev_response_created("resp-spawn"),
                ev_function_call_with_namespace(
                    "spawn-worker",
                    namespace,
                    "spawn_agent",
                    &spawn_arguments.to_string(),
                ),
                ev_completed("resp-spawn"),
            ]),
            sse_completed("resp-first-completion"),
            sse_completed("resp-second-completion"),
        ],
    )
    .await;
    // Child completion can trigger another parent request after the parent finishes.
    mount_sse_once(&server, sse_completed("resp-child-notification")).await;
    let test = step_settings_test()
        .with_config(enable_optional_agent_tools)
        .with_config(|config| {
            config
                .features
                .enable(Feature::SubagentThreadEnvironments)
                .expect("enable configured environment inheritance");
            config
                .features
                .enable(Feature::DeferredExecutor)
                .expect("enable deferred executor");
            config
                .features
                .enable(Feature::Collab)
                .expect("enable collab");
            config
                .features
                .enable(Feature::MultiAgentV2)
                .expect("enable V2");
            for model in &mut config.model_catalog.as_mut().expect("model catalog").models {
                // An effort-only override must be validated against B, not the turn's initial A.
                model.supported_reasoning_levels = if model.slug == MODEL_B {
                    vec![ReasoningEffort::Medium, ReasoningEffort::High]
                } else {
                    vec![ReasoningEffort::Low]
                }
                .into_iter()
                .map(|effort| ReasoningEffortPreset {
                    description: effort.to_string(),
                    effort,
                })
                .collect();
                model.supports_reasoning_summary_parameter = true;
                model.use_responses_lite = false;
            }
        })
        .build_with_auto_env(&server)
        .await?;
    let mut created_threads = test.thread_manager.subscribe_thread_created();
    let configured = test.codex.environment_selections().await;
    let mut temporary = test.executor_environment().selection().clone();
    temporary.cwd = test.workspace_path_uri("turn-only-workspace")?;
    temporary.workspace_roots = vec![temporary.cwd.clone()];
    temporary.config =
        EnvironmentConfigState::Ready(environment_config_for_selection(&test.config, &temporary));
    test.fs()
        .create_directory(
            &temporary.cwd,
            CreateDirectoryOptions {
                recursive: false,
                follow_symlinks: true,
            },
            /*sandbox*/ None,
        )
        .await?;
    let request = start_paused_turn(&test.codex).await?;
    apply_turn_settings(
        &test.codex,
        &request.turn_id,
        TurnSettingsUpdate {
            model: Some(MODEL_B.to_string()),
            effort: Some(Some(ReasoningEffort::High)),
            summary: Some(ReasoningSummary::Detailed),
            environments: Some(vec![temporary.into_request()]),
            ..Default::default()
        },
    )
    .await?;
    let instruction = |text: &str, retention: &str| {
        serde_json::from_value::<InjectedResponseItem>(json!({
            "item": {"type": "message", "role": "developer", "content": [{"type": "input_text", "text": text}]},
            "retention": retention,
        }))
    };
    test.codex
        .inject_response_items_with_retention(vec![
            instruction("Send progress updates.", "alwaysInThread")?,
            instruction("Read the worker log.", "alwaysInChildren")?,
        ])
        .await?;
    answer_paused_turn(&test.codex, &request).await?;

    let child_thread_id = tokio::time::timeout(
        std::time::Duration::from_secs(/*secs*/ 10),
        created_threads.recv(),
    )
    .await??;
    let child_thread = test.thread_manager.get_thread(child_thread_id).await?;
    for thread in [child_thread.as_ref(), test.codex.as_ref()] {
        wait_for_event(thread, |event| matches!(event, EventMsg::TurnComplete(_))).await;
    }
    assert_eq!(child_thread.environment_selections().await, configured);

    let requests = response_mock.requests();
    let child_request = requests
        .iter()
        .find(|request| request.header("thread-id") == Some(child_thread_id.to_string()))
        .expect("child should make a model request");
    assert!(
        requests
            .iter()
            .any(|request| request.body_contains_text("Send progress updates."))
    );
    assert!(!child_request.body_contains_text("Send progress updates."));
    assert!(child_request.body_contains_text("Read the worker log."));
    assert_eq!(
        request_settings(child_request),
        json!({
            "model": MODEL_B,
            "reasoning": { "effort": ReasoningEffort::High, "summary": "detailed" },
            "service_tier": null,
        })
    );

    Ok(())
}
