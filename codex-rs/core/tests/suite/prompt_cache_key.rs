use std::time::Duration;

use anyhow::Result;
use codex_core::PromptCacheKey;
use codex_core::StartThreadOptions;
use codex_features::Feature;
use codex_login::CodexAuth;
use codex_protocol::protocol::ThreadHistoryMode;
use codex_protocol::protocol::TurnEnvironmentSelection;
use core_test_support::enable_optional_agent_tools;
use core_test_support::responses::ev_assistant_message;
use core_test_support::responses::ev_completed;
use core_test_support::responses::ev_function_call_with_namespace;
use core_test_support::responses::ev_response_created;
use core_test_support::responses::mount_sse_once;
use core_test_support::responses::mount_sse_once_match;
use core_test_support::responses::sse;
use core_test_support::responses::start_mock_server;
use core_test_support::test_codex::TestCodex;
use core_test_support::test_codex::test_codex;
use pretty_assertions::assert_eq;
use serde_json::Value;
use serde_json::json;

const ROOT_PROMPT: &str = "delegate the cache audit";
const CHILD_TASK: &str = "inspect the repository";
const SPAWN_CALL_ID: &str = "spawn-worker";
const AGENTS_NAMESPACE: &str = "agents";

async fn start_with_prompt_cache_key(test: &mut TestCodex, policy: PromptCacheKey) -> Result<()> {
    let thread = test
        .thread_manager
        .start_thread(StartThreadOptions {
            prompt_cache_key: policy,
            ..test.start_thread_options().await
        })
        .await?;
    test.codex = thread.thread;
    test.session_configured = thread.session_configured;
    Ok(())
}

fn expected_prompt_cache_key(policy: &PromptCacheKey, session_id: &str) -> Option<Value> {
    match policy {
        PromptCacheKey::SessionDerived => Some(json!(session_id)),
        PromptCacheKey::Custom(key) => Some(json!(key)),
        PromptCacheKey::Omit => None,
    }
}

#[test_case::test_case(PromptCacheKey::SessionDerived; "session_derived")]
#[test_case::test_case(PromptCacheKey::Custom("shared-prefix".to_string()); "custom")]
#[test_case::test_case(PromptCacheKey::Omit; "omitted")]
#[tokio::test]
async fn prompt_cache_key_policy_applies_across_turns(policy: PromptCacheKey) -> Result<()> {
    let server = start_mock_server().await;
    let mut test = test_codex()
        .with_auth(CodexAuth::from_api_key("dummy"))
        .build_with_auto_env(&server)
        .await?;
    start_with_prompt_cache_key(&mut test, policy.clone()).await?;
    let session_id = test.session_configured.session_id.to_string();
    let expected_key = expected_prompt_cache_key(&policy, &session_id);

    for turn in ["first", "second"] {
        let response = mount_sse_once(&server, sse(vec![ev_completed(turn)])).await;
        test.submit_text_turn(turn).await?;
        let request = response.single_request();
        let body = request.body_json();
        assert_eq!(
            (
                body.get("prompt_cache_key"),
                request.header("session-id"),
                request.header("thread-id"),
            ),
            (
                expected_key.as_ref(),
                Some(session_id.clone()),
                Some(test.session_configured.thread_id.to_string()),
            ),
        );
    }
    Ok(())
}

#[test_case::test_case(PromptCacheKey::SessionDerived; "session_derived")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn api_key_subagent_inherits_prompt_cache_key_policy(policy: PromptCacheKey) -> Result<()> {
    let server = start_mock_server().await;
    let spawn_args = serde_json::to_string(&json!({
        "agent_type": "default",
        "message": CHILD_TASK,
        "task_name": "worker",
        "fork_turns": "all",
    }))?;
    let root_request = mount_sse_once(
        &server,
        sse(vec![
            ev_response_created("root-response-1"),
            ev_function_call_with_namespace(
                SPAWN_CALL_ID,
                AGENTS_NAMESPACE,
                "spawn_agent",
                &spawn_args,
            ),
            ev_completed("root-response-1"),
        ]),
    )
    .await;
    let child_request = mount_sse_once_match(
        &server,
        wiremock::matchers::header("x-openai-subagent", "collab_spawn"),
        sse(vec![
            ev_response_created("child-response"),
            ev_assistant_message("child-message", "inspection complete"),
            ev_completed("child-response"),
        ]),
    )
    .await;
    mount_sse_once(
        &server,
        sse(vec![
            ev_response_created("root-response-2"),
            ev_assistant_message("root-message", "worker finished"),
            ev_completed("root-response-2"),
        ]),
    )
    .await;

    let mut builder = test_codex()
        .with_config(enable_optional_agent_tools)
        .with_auth(CodexAuth::from_api_key("dummy"))
        .with_config(|config| {
            config
                .features
                .enable(Feature::Collab)
                .expect("test config should allow feature update");
            config
                .features
                .enable(Feature::MultiAgentV2)
                .expect("test config should allow feature update");
        });
    let mut test = builder.build(&server).await?;
    start_with_prompt_cache_key(&mut test, policy.clone()).await?;
    let expected_session_id = test.session_configured.session_id.to_string();
    let expected_cache_key = expected_prompt_cache_key(&policy, &expected_session_id);
    test.submit_turn(ROOT_PROMPT).await?;

    let root_request = root_request.single_request();
    let root_thread_id = root_request.header("thread-id").expect("root thread ID");
    let child_request = tokio::time::timeout(
        Duration::from_secs(10),
        child_request.wait_for_request(/*index*/ 0),
    )
    .await?;
    let child_thread_id = child_request.header("thread-id").expect("child thread ID");

    assert_eq!(
        (
            root_request.body_json().get("prompt_cache_key").cloned(),
            child_request.body_json().get("prompt_cache_key").cloned(),
        ),
        (expected_cache_key.clone(), expected_cache_key),
    );
    assert_eq!(
        json!({
            "differentThreadIds": root_thread_id != child_thread_id,
            "root": {
                "sessionId": root_request.header("session-id"),
                "threadId": &root_thread_id,
                "clientRequestId": root_request.header("x-client-request-id"),
            },
            "child": {
                "sessionId": child_request.header("session-id"),
                "threadId": &child_thread_id,
                "clientRequestId": child_request.header("x-client-request-id"),
            },
        }),
        json!({
            "differentThreadIds": true,
            "root": {
                "sessionId": &expected_session_id,
                "threadId": &root_thread_id,
                "clientRequestId": &root_thread_id,
            },
            "child": {
                "sessionId": &expected_session_id,
                "threadId": &child_thread_id,
                "clientRequestId": &child_thread_id,
            },
        })
    );

    Ok(())
}

#[test_case::test_case(/*ephemeral*/ false, ThreadHistoryMode::Legacy; "saved")]
#[test_case::test_case(/*ephemeral*/ true, ThreadHistoryMode::Legacy; "ephemeral")]
#[test_case::test_case(/*ephemeral*/ false, ThreadHistoryMode::Paginated; "saved_paginated")]
#[tokio::test]
async fn root_fork_shares_cache_routing_but_keeps_session_identity(
    ephemeral: bool,
    history_mode: ThreadHistoryMode,
) -> Result<()> {
    use codex_core::ForkSnapshot;
    use core_test_support::responses::mount_sse_sequence;

    let server = start_mock_server().await;
    let response_ids = if ephemeral {
        vec!["parent", "fork"]
    } else {
        vec!["parent", "fork", "resumed"]
    };
    let requests = mount_sse_sequence(
        &server,
        response_ids
            .into_iter()
            .map(|id| sse(vec![ev_completed(id)]))
            .collect(),
    )
    .await;
    let mut test = test_codex()
        .with_history_mode(history_mode)
        .with_config(move |config| {
            if ephemeral {
                // Both requests must expose the same tools; transient forks have no Board.
                config.features.disable(Feature::AgentMessageBoard).unwrap();
            }
        })
        .build_with_auto_env(&server)
        .await?;
    test.submit_text_turn("parent").await?;
    test.codex.flush_rollout().await?;
    let parent_session = test.session_configured.session_id.to_string();
    let mut config = test.config.clone();
    config.ephemeral = ephemeral;
    let options = StartThreadOptions {
        environments: Some(
            test.codex
                .environment_selections()
                .await
                .into_iter()
                .map(TurnEnvironmentSelection::into_request)
                .collect(),
        ),
        history_mode: Some(history_mode),
        ..StartThreadOptions::new(config)
    };
    let fork = match history_mode {
        ThreadHistoryMode::Legacy => {
            test.thread_manager
                .fork_legacy_thread(
                    ForkSnapshot::TruncateBeforeNthUserMessage(usize::MAX),
                    options,
                    test.codex.rollout_path().expect("parent rollout"),
                )
                .await?
        }
        ThreadHistoryMode::Paginated => {
            let prepared = test
                .thread_store
                .prepare_fork(codex_thread_store::PrepareForkParams {
                    thread_id: test.session_configured.thread_id,
                    boundary: codex_thread_store::ForkBoundary::Latest,
                })
                .await?;
            test.thread_manager
                .fork_prepared_thread(
                    options,
                    prepared,
                    codex_thread_store::InheritedHistoryVisibility::Full,
                )
                .await?
        }
    };
    let fork_session = fork.session_configured.session_id.to_string();
    assert_ne!(fork_session, parent_session);
    test.codex = fork.thread;
    test.submit_text_turn("side").await?;
    if !ephemeral {
        let fork_path = test.codex.rollout_path().expect("saved fork rollout");
        test.codex.shutdown_and_wait().await?;
        let context = test
            .thread_store
            .load_latest_model_context(codex_thread_store::LoadThreadHistoryParams {
                thread_id: fork.thread_id,
                include_archived: false,
            })
            .await?;
        let resumed = test
            .thread_manager
            .resume_thread_with_history(
                test.config.clone(),
                codex_history::InitialHistory::Resumed(codex_history::ResumedHistory {
                    history_revision: context.revision,
                    conversation_id: fork.thread_id,
                    history: std::sync::Arc::new(context.items),
                    rollout_path: Some(fork_path),
                }),
                codex_core::test_support::auth_manager_from_auth(CodexAuth::from_api_key("dummy")),
                /*parent_trace*/ None,
                codex_protocol::mcp::ClientMcpExtensions::default(),
            )
            .await?;
        assert_eq!(
            resumed.session_configured.session_id.to_string(),
            fork_session
        );
        test.codex = resumed.thread;
        test.submit_text_turn("resumed").await?;
    }
    let requests = requests.requests();
    assert_eq!(requests.len(), if ephemeral { 2 } else { 3 });
    for request in &requests[1..] {
        let body = request.body_json();
        let metadata: Value = serde_json::from_str(
            body["client_metadata"]["x-codex-turn-metadata"]
                .as_str()
                .expect("turn metadata"),
        )?;
        assert_eq!(
            json!({
                "cache": body["prompt_cache_key"],
                "route": request.header("session-id"),
                "session": metadata["session_id"],
                "thread": request.header("thread-id"),
                "tools": body["tools"],
            }),
            json!({
                "cache": parent_session, "route": parent_session,
                "session": fork_session, "thread": fork.thread_id.to_string(),
                "tools": requests[0].body_json()["tools"],
            }),
        );
    }
    Ok(())
}
