//! Exercises retained child history and message delivery across interruption and eviction.

use super::*;
use crate::suite::settings_commits::COMMITTED_MODEL;
use crate::suite::settings_commits::PauseAfterCommit;
use codex_core::config::Config;
use codex_extension_api::ExtensionRegistryBuilder;
use codex_extension_api::MessageLifecycleContributor;
use codex_extension_api::MessageLifecycleInput;
use codex_protocol::ThreadId;
use codex_protocol::protocol::AgentStatus;
use codex_protocol::protocol::MultiAgentVersion;
use codex_protocol::protocol::Op;
use core_test_support::ThreadIdle;
use core_test_support::enable_optional_agent_tools;
use pretty_assertions::assert_eq;
use std::collections::HashSet;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::mpsc;
use tokio::sync::oneshot;

#[derive(Default)]
struct Messages(Mutex<HashSet<uuid::Uuid>>);
impl MessageLifecycleContributor for Messages {
    fn on_publish(&self, input: &MessageLifecycleInput) {
        let mut pending = self.0.lock().expect("messages lock");
        let token = uuid::Uuid::new_v4();
        input.data.insert(token);
        assert!(pending.insert(token));
    }
    fn on_consumed(&self, input: &MessageLifecycleInput, _recipient: ThreadId) {
        let mut pending = self.0.lock().expect("messages lock");
        let token = input.data.remove::<uuid::Uuid>().expect("published token");
        assert!(pending.remove(token.as_ref()));
    }
}

fn one_worker_slot(
    extensions: ExtensionRegistryBuilder<Config>,
) -> core_test_support::test_codex::TestCodexBuilder {
    test_codex()
        .with_config(enable_optional_agent_tools)
        .with_extensions(Arc::new(extensions.build()))
        // SEN honors inherited V3 but does not select V3 from the catalog.
        .with_inherited_multi_agent_version(MultiAgentVersion::V3)
        .with_model_info_override("gpt-5.6-sol", |model| {
            model.tool_mode = Some(codex_protocol::openai_models::ToolMode::Direct);
        })
        .with_config(|config| {
            config
                .features
                .enable(Feature::MultiAgentV2)
                .expect("configure agent tools");
            config
                .features
                .disable(Feature::WakeOnAgentMessages)
                .expect("configure agent tools");
            config.multi_agent_v2.max_concurrent_threads_per_session = 2;
        })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v3_message_wakes_require_a_slot_only_for_idle_workers() -> Result<()> {
    const BLOCKED: &str = "This attempt should be rejected";
    const ACTIVE: &str = "Finish the current task";
    const RETRY: &str = "Continue the original task";
    skip_if_no_network!(Ok(()));
    let server = start_mock_server().await;
    let mut extensions = ExtensionRegistryBuilder::new();
    extensions.thread_lifecycle_contributor(Arc::new(ThreadIdle));
    let test = one_worker_slot(extensions)
        .build_with_auto_env(&server)
        .await?;
    let mut created = test.thread_manager.subscribe_thread_created();
    let call = async |id, tool, args| {
        let mock = mount_root_collaboration_call(&server, id, id, tool, args).await;
        test.submit_turn(id).await?;
        ThreadIdle::wait(&test.codex).await;
        mock.function_call_output_text(id)
            .context("parent tool output")
    };
    let spawn = async |id, name: &str, task: &str| {
        call(
            id,
            "spawn_agent",
            json!({"agent_type": "default", "task_name": name, "message": task, "fork_turns": "none"}),
        )
        .await
    };
    let send = async |id, target: &str, message: &str| {
        call(
            id,
            "send_message",
            json!({"target": target, "message": message}),
        )
        .await
    };

    mount_completed_worker(&server, FIRST_TASK, "spawn-first").await;
    spawn("spawn-first", "first", FIRST_TASK).await?;
    let first = created.recv().await?;
    ThreadIdle::wait(test.thread_manager.get_thread(first).await?.as_ref()).await;

    let wait = async |task: &'static str, parent_call: &'static str| {
        mount_sse_once_match(
            &server,
            move |r: &wiremock::Request| {
                body_contains(r, task) && !has_function_call_output(r, parent_call)
            },
            sse(vec![
                ev_function_call_with_namespace(
                    "waiting",
                    MULTI_AGENT_V2_NAMESPACE,
                    "wait_agent",
                    r#"{"reason":""}"#,
                ),
                ev_completed("waiting"),
            ]),
        )
        .await
    };
    wait(SECOND_TASK, "spawn-second").await;
    spawn("spawn-second", "second", SECOND_TASK).await?;
    let second = test
        .thread_manager
        .get_thread(created.recv().await?)
        .await?;
    wait_for_event(
        &second,
        |event| matches!(event, EventMsg::ItemStarted(item) if item.item.id() == "waiting"),
    )
    .await;
    assert_eq!(
        send("blocked-wake", "first", BLOCKED).await?,
        "collab tool failed: agent thread limit reached"
    );
    let stop = |id| {
        ev_function_call_with_namespace(
            id,
            MULTI_AGENT_V2_NAMESPACE,
            "stop_agent",
            r#"{"target":"/root/second"}"#,
        )
    };
    // The stream closes after the stop call but before response.completed.
    mount_sse_once_match(
        &server,
        |r: &wiremock::Request| has_function_call_output(r, "waiting") && body_contains(r, ACTIVE),
        sse(vec![stop("cut-short")]),
    )
    .await;
    // On retry, the failed send must reach the worker despite the same-batch stop.
    mount_sse_once_match(
        &server,
        |r: &wiremock::Request| has_function_call_output(r, "cut-short"),
        sse(vec![
            ev_function_call_with_namespace(
                "send-full",
                MULTI_AGENT_V2_NAMESPACE,
                "send_message",
                &json!({"target": "/root/first", "message": BLOCKED}).to_string(),
            ),
            stop("stop-self"),
            ev_completed("report-and-stop"),
        ]),
    )
    .await;
    let mut progress = ev_assistant_message("progress", "Checking the first worker.");
    progress["item"]["phase"] = json!("commentary");
    let correction = mount_sse_once_match(
        &server,
        |r: &wiremock::Request| has_function_call_output(r, "send-full"),
        sse(vec![progress, stop("finish"), ev_completed("done")]),
    )
    .await;
    assert_eq!(send("send-active", "second", ACTIVE).await?, "");
    let end = wait_for_event(&second, |event| matches!(event, EventMsg::TurnComplete(_))).await;
    assert!(
        matches!(&end, EventMsg::TurnComplete(done) if done.error.is_none()),
        "{end:?}"
    );
    ThreadIdle::wait(&second).await;
    assert_eq!(second.agent_status().await, AgentStatus::Completed(None));
    assert_eq!(
        correction.function_call_output_text("send-full").as_deref(),
        Some("collab tool failed: agent thread limit reached")
    );
    assert_eq!(
        correction.function_call_output_text("stop-self").as_deref(),
        Some("")
    );
    let requests = server.received_requests().await.unwrap();
    assert!(
        !requests
            .iter()
            .any(|r| has_function_call_output(r, "finish"))
    );

    // Self-stop freed the only slot. The parent can now wake and stop the first worker.
    let retry = wait(RETRY, "retry-wake").await;
    assert_eq!(send("retry-wake", "first", RETRY).await?, "");
    let first = test.thread_manager.get_thread(first).await?;
    wait_for_event(
        &first,
        |event| matches!(event, EventMsg::ItemStarted(item) if item.item.id() == "waiting"),
    )
    .await;
    assert_eq!(
        call("stop-first", "stop_agent", json!({"target":"first"})).await?,
        ""
    );
    assert_eq!(first.agent_status().await, AgentStatus::Interrupted);
    let request = retry
        .requests()
        .into_iter()
        .find(|r| r.body_contains_text(RETRY) && !r.has_function_call("retry-wake"))
        .context("retried worker request")?;
    assert!(request.body_contains_text(FIRST_TASK));
    assert!(!request.body_contains_text(BLOCKED));
    test.codex.shutdown_and_wait().await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn idle_mail_survives_eviction_and_preserves_followup_order() -> Result<()> {
    const MAIL: &str = "Keep this note for later";
    const LATE_MAIL: &str = "Another note while unloaded";
    const FOLLOWUP: &str = "Read the pending note";
    const AFTER_FOLLOWUP: &str = "This note must follow the new task";
    let server = start_mock_server().await;
    mount_root_collaboration_call(
        &server,
        FIRST_PROMPT,
        "first-call",
        "spawn_agent",
        json!({ "agent_type": "default", "message": FIRST_TASK, "task_name": "first", "fork_turns": "none" }),
    )
    .await;
    mount_completed_worker(&server, FIRST_TASK, "first-call").await;
    let (entered_tx, entered_rx) = oneshot::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let mut extensions = ExtensionRegistryBuilder::<Config>::new();
    extensions.config_contributor(Arc::new(PauseAfterCommit {
        gate: Mutex::new(Some((entered_tx, release_rx))),
    }));
    extensions.thread_lifecycle_contributor(Arc::new(ThreadIdle));
    let messages = Arc::new(Messages::default());
    extensions.message_lifecycle_contributor(messages.clone());
    let test = test_codex()
        .with_config(enable_optional_agent_tools)
        .with_model("gpt-5.6-sol")
        .with_extensions(Arc::new(extensions.build()))
        .with_config(|config| {
            config.features.enable(Feature::Collab).unwrap();
            config.features.enable(Feature::MultiAgentV2).unwrap();
            config.multi_agent_v2.max_concurrent_threads_per_session = 2;
            config.multi_agent_v2.hide_spawn_agent_metadata = true;
        })
        .build_with_auto_env(&server)
        .await?;
    let mut created = test.thread_manager.subscribe_thread_created();
    test.submit_turn(FIRST_PROMPT).await?;
    ThreadIdle::wait(&test.codex).await;
    let first_id = created.recv().await?;
    let first = test.thread_manager.get_thread(first_id).await?;
    wait_for_event(&first, |event| matches!(event, EventMsg::TurnComplete(_))).await;
    ThreadIdle::wait(&first).await;

    mount_root_collaboration_call(
        &server,
        "send a note",
        "queued-mail",
        "send_message",
        json!({ "target": "first", "message": MAIL }),
    )
    .await;
    test.submit_turn("send a note").await?;
    ThreadIdle::wait(&test.codex).await;
    // Wait for delivery through the submission queue before attempting eviction.
    submit_thread_settings(&first, ThreadSettingsOverrides::default()).await?;
    assert_eq!(
        first.agent_status().await,
        AgentStatus::Completed(Some("worker completed".into()))
    );
    drop(first);

    mount_root_collaboration_call(
        &server,
        "spawn while child is idle",
        "replacement-spawn",
        "spawn_agent",
        json!({ "agent_type": "default", "message": SECOND_TASK, "task_name": "replacement", "fork_turns": "none" }),
    )
    .await;
    mount_completed_worker(&server, SECOND_TASK, "replacement-spawn").await;
    test.submit_turn("spawn while child is idle").await?;
    ThreadIdle::wait(&test.codex).await;
    let replacement_id = created.recv().await?;
    let replacement = test.thread_manager.get_thread(replacement_id).await?;
    wait_for_event(&replacement, |event| {
        matches!(event, EventMsg::TurnComplete(_))
    })
    .await;
    ThreadIdle::wait(&replacement).await;
    assert!(test.thread_manager.get_thread(first_id).await.is_err());
    assert_eq!(test.thread_manager.list_thread_ids().await.len(), 2);
    mount_root_collaboration_call(
        &server,
        "send while unloaded",
        "late-mail",
        "send_message",
        json!({ "target": "first", "message": LATE_MAIL }),
    )
    .await;
    test.submit_turn("send while unloaded").await?;
    ThreadIdle::wait(&test.codex).await;
    assert!(test.thread_manager.get_thread(first_id).await.is_err());

    let retained = messages.0.lock().unwrap().clone();
    assert_eq!(retained.len(), 2);
    // Reload without starting a turn, then hold dispatch while both tools submit.
    // The older queued notes must precede the follow-up, and the newer note must follow it.
    test.thread_manager
        .ensure_multi_agent_v2_child_loaded(first_id)
        .await?;
    let resumed = test.thread_manager.get_thread(first_id).await?;
    resumed
        .submit(Op::ThreadSettings {
            thread_settings: ThreadSettingsOverrides {
                model: Some(COMMITTED_MODEL.to_string()),
                ..Default::default()
            },
            reply: None,
        })
        .await?;
    entered_rx.await?;
    mount_root_collaboration_call(
        &server,
        "drain the note",
        "followup",
        "followup_task",
        json!({ "target": "first", "message": FOLLOWUP }),
    )
    .await;
    let (at_sampling, pending_at_sampling) = mpsc::channel();
    mount_sse_once_match(
        &server,
        move |request: &wiremock::Request| {
            let matches =
                body_contains(request, FOLLOWUP) && !has_function_call_output(request, "followup");
            if matches {
                at_sampling
                    .send(messages.0.lock().unwrap().clone())
                    .unwrap();
            }
            matches
        },
        sse(vec![
            ev_response_created("worker-wait"),
            ev_function_call_with_namespace(
                "wait-note",
                MULTI_AGENT_V2_NAMESPACE,
                "wait_agent",
                r#"{"reason":"","timeout_ms":1}"#,
            ),
            ev_completed("worker-wait"),
        ]),
    )
    .await;
    let delivered = mount_sse_once_match(
        &server,
        |request: &wiremock::Request| has_function_call_output(request, "wait-note"),
        sse(vec![
            ev_assistant_message("done", "Read all notes"),
            ev_completed("done"),
        ]),
    )
    .await;
    test.submit_turn("drain the note").await?;
    ThreadIdle::wait(&test.codex).await;
    mount_root_collaboration_call(
        &server,
        "send after followup",
        "after-followup",
        "send_message",
        json!({ "target": "first", "message": AFTER_FOLLOWUP }),
    )
    .await;
    test.submit_turn("send after followup").await?;
    ThreadIdle::wait(&test.codex).await;
    release_tx.send(())?;
    wait_for_event(&resumed, |event| matches!(event, EventMsg::TurnComplete(_))).await;
    ThreadIdle::wait(&resumed).await;
    assert!(
        pending_at_sampling.try_recv()?.is_disjoint(&retained),
        "both retained publications must be consumed before the first resumed sample"
    );
    let request = delivered
        .requests()
        .into_iter()
        .find(|request| request.function_call_output_text("wait-note").is_some())
        .expect("worker continuation after waiting for mail");
    let messages = request.inputs_of_type("agent_message");
    let expected = [MAIL, LATE_MAIL, FOLLOWUP, AFTER_FOLLOWUP];
    let received = messages
        .iter()
        .filter_map(|item| {
            expected
                .iter()
                .find(|text| item.to_string().contains(**text))
                .copied()
        })
        .collect::<Vec<_>>();
    assert_eq!(received, expected);
    assert_eq!(test.thread_manager.list_thread_ids().await.len(), 2);

    test.thread_manager
        .shutdown_all_threads_bounded(Duration::from_secs(5))
        .await;
    Ok(())
}
