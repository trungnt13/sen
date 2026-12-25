//! Exercises remote command hooks, network approval cleanup, and interruption.

use super::accept_initialized_exec_server;
use super::read_exec_server_json;
use super::send_exec_server_json;
use anyhow::Context;
use anyhow::Result;
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use codex_config::test_support::CloudConfigBundleFixture;
use codex_core::TurnInputRequest;
use codex_exec_server::ExecParams;
use codex_extension_api::ExtensionData;
use codex_extension_api::ExtensionFuture;
use codex_extension_api::ExtensionRegistryBuilder;
use codex_extension_api::ToolCallOutcome;
use codex_extension_api::ToolCallSource;
use codex_extension_api::ToolFinishInput;
use codex_extension_api::ToolLifecycleContributor;
use codex_extension_api::ToolLifecycleFuture;
use codex_extension_api::TurnLifecycleContributor;
use codex_history::RolloutItem;
use codex_network_proxy::NetworkProxyConfig;
use codex_network_proxy::environment_policy_from_config;
use codex_protocol::config_types::ApprovalsReviewer;
use codex_protocol::items::CommandExecutionStatus;
use codex_protocol::items::TurnItem;
use codex_protocol::models::PermissionProfile;
use codex_protocol::models::ResponseItem;
use codex_protocol::protocol::AskForApproval;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::Op;
use codex_protocol::protocol::ReviewDecision;
use codex_protocol::protocol::ThreadHistoryMode;
use codex_protocol::protocol::ThreadSettingsOverrides;
use codex_protocol::user_input::UserInput;
use codex_rollout::RolloutRecorder;
use core_test_support::responses::ev_assistant_message;
use core_test_support::responses::ev_completed;
use core_test_support::responses::ev_exec_command_call_with_args;
use core_test_support::responses::ev_function_call;
use core_test_support::responses::sse;
use core_test_support::responses::start_mock_server;
use core_test_support::startup::STARTUP_TIMEOUT;
use core_test_support::test_codex::environment_config_for_selection;
use core_test_support::test_codex::test_codex;
use core_test_support::wait_for_event;
use core_test_support::wait_for_event_match;
use pretty_assertions::assert_eq;
use serde_json::Value;
use serde_json::json;
use std::fs;
use std::sync::Arc;
use std::time::Duration;
use test_case::test_case;
use tokio::net::TcpListener;
use tokio::net::TcpStream;
use tokio::sync::Notify;
use tokio::time::timeout;
use tokio_tungstenite::WebSocketStream;

async fn respond_to_setup_or_hook_request(
    websocket: &mut WebSocketStream<TcpStream>,
    request: &Value,
) {
    let result = match request["method"].as_str() {
        Some("environment/info") => json!({
            "shell": {"name": "powershell", "path": "C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe"},
            "platformOs": "windows",
            "capabilities": {"networkProxyLaunch": true}
        }),
        Some("fs/getMetadata" | "fs/readFile" | "fs/readDirectory") => {
            send_exec_server_json(
                websocket,
                json!({
                    "id": request["id"],
                    "error": {"code": -32004, "message": "not found"}
                }),
            )
            .await;
            return;
        }
        Some("fs/canonicalize") => json!({"path": request["params"]["path"]}),
        Some("fs/walk") => json!({"entries": [], "errors": [], "truncated": false}),
        Some("process/write") => json!({"status": "accepted"}),
        Some("process/read") => {
            json!({"chunks": [], "nextSeq": 1, "exited": true, "exitCode": 0, "closed": true})
        }
        _ => panic!("unexpected setup or hook request: {request}"),
    };
    send_exec_server_json(websocket, json!({"id": request["id"], "result": result})).await;
}

#[derive(Default)]
struct HistoryGate {
    prompt_pending: Notify,
    recording: Notify,
    decline: tokio_util::sync::CancellationToken,
    release: tokio_util::sync::CancellationToken,
    finished: Notify,
}

impl ToolLifecycleContributor for HistoryGate {
    fn on_tool_finish<'a>(&'a self, input: ToolFinishInput<'a>) -> ToolLifecycleFuture<'a> {
        Box::pin(async move {
            if input.call_id == "interrupted-startup" {
                self.finished.notify_one();
            }
        })
    }
}

impl TurnLifecycleContributor for HistoryGate {
    fn on_item_completed<'a>(
        &'a self,
        _thread_store: &'a ExtensionData,
        _turn_store: &'a ExtensionData,
        item: &'a TurnItem,
    ) -> ExtensionFuture<'a, ()> {
        Box::pin(async move {
            match item {
                TurnItem::AgentMessage(_) => self.recording.notify_one(),
                TurnItem::CommandExecution(command) if command.id == "prompt" => {
                    self.decline.cancel()
                }
                _ => return,
            }
            self.release.cancelled().await;
        })
    }
}

#[test_case(false; "direct")]
#[test_case(true; "code_mode")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_during_stdin_review_preserves_the_terminal(code_mode: bool) -> Result<()> {
    use codex_features::Feature;
    use codex_protocol::approvals::ExecApprovalKind;
    use core_test_support::fs_wait::wait_for_path_exists;
    use core_test_support::responses::ev_custom_tool_call;
    use core_test_support::responses::mount_sse_sequence;

    core_test_support::skip_if_host_windows!(Ok(()));
    core_test_support::skip_if_no_network!(Ok(()));
    core_test_support::skip_if_sandbox!(Ok(()));
    struct StdinOutcome(tokio::sync::watch::Sender<Option<(ToolCallOutcome, ToolCallSource)>>);

    impl ToolLifecycleContributor for StdinOutcome {
        fn on_tool_finish<'a>(&'a self, input: ToolFinishInput<'a>) -> ToolLifecycleFuture<'a> {
            Box::pin(async move {
                if input.tool_name.name == "write_stdin" {
                    self.0.send_replace(Some((input.outcome, input.source)));
                }
            })
        }
    }

    let (outcome, mut stdin_finished) = tokio::sync::watch::channel(None);
    let mut extensions = ExtensionRegistryBuilder::new();
    extensions.tool_lifecycle_contributor(Arc::new(StdinOutcome(outcome)));
    let server = start_mock_server().await;
    let test = test_codex()
        .with_extensions(Arc::new(extensions.build()))
        .with_history_mode(ThreadHistoryMode::Paginated)
        .with_config(move |config| {
            config.approvals_reviewer = ApprovalsReviewer::User;
            if code_mode {
                config
                    .features
                    .enable(Feature::CodeMode)
                    .expect("enable Code Mode");
                // Keep the callback live after the originating turn is cancelled.
                config
                    .features
                    .disable(Feature::CodeModeInterrupt)
                    .expect("disable cell interruption");
            }
        })
        .build(&server)
        .await?;

    // Capture only the first line so a fresh write cannot mask a stale write.
    let terminal = ev_exec_command_call_with_args(
        "shell",
        &json!({
            "cmd": r#"read -r line && echo "$line" > first.tmp && mv first.tmp first-line"#,
            "tty": true,
            "yield_time_ms": 250,
        }),
    );
    let stdin = |chars: &str| {
        json!({"session_id": 1000, "chars": chars, "yield_time_ms": 5000}).to_string()
    };
    let stale = stdin("stale\n");
    let mut responses = vec![
        sse(vec![terminal, ev_completed("open")]),
        sse(vec![ev_completed("opened")]),
    ];
    let mut batch = Vec::new();
    if code_mode {
        // Let exec yield its exclusive dispatch lock before the sibling can ask for approval.
        responses.push(sse(vec![
            ev_custom_tool_call(
                "nested",
                "exec",
                &format!("yield_control(); await tools.write_stdin({stale});"),
            ),
            ev_completed("yielded"),
        ]));
    } else {
        batch.push(ev_function_call("write", "write_stdin", &stale));
    }
    batch.push(ev_exec_command_call_with_args(
        "prompt",
        &json!({
            "cmd": "echo pending",
            "sandbox_permissions": "require_escalated",
            "justification": "Run outside the sandbox?",
        }),
    ));
    batch.push(ev_completed("batch"));
    responses.push(sse(batch));
    mount_sse_sequence(&server, responses).await;

    test.submit_turn("open a terminal").await?;
    // Narrow the next turn's permissions so writing to the existing terminal needs approval.
    test.codex
        .start_or_steer_turn(
            TurnInputRequest::user_input(vec![UserInput::Text {
                text: "send input".into(),
                text_elements: Vec::new(),
            }])
            .with_thread_settings(ThreadSettingsOverrides {
                approval_policy: Some(AskForApproval::OnRequest),
                permission_profile: Some(PermissionProfile::workspace_write()),
                ..Default::default()
            }),
        )
        .await?;
    // A sibling command prompt keeps the originating turn live even after Code Mode yields.
    let mut stdin_prompt = None;
    for _ in 0..2 {
        let prompt = wait_for_event_match(&test.codex, |event| match event {
            EventMsg::ExecApprovalRequest(prompt) => Some(prompt.clone()),
            _ => None,
        })
        .await;
        if prompt.kind == ExecApprovalKind::WriteStdin {
            assert_eq!(prompt.call_id, "shell");
            assert!(stdin_prompt.replace(prompt).is_none());
        } else {
            assert_eq!(prompt.call_id, "prompt");
        }
    }
    let prompt = stdin_prompt.context("missing stdin review")?;
    let turn_id = prompt.turn_id.clone();
    test.codex
        .submit(Op::ExecApproval {
            id: prompt.effective_approval_id(),
            turn_id: Some(prompt.turn_id),
            decision: ReviewDecision::Abort,
        })
        .await?;
    wait_for_event(&test.codex, |event| {
        matches!(event, EventMsg::TurnAborted(event) if event.turn_id.as_deref() == Some(turn_id.as_str()))
    })
    .await;
    timeout(STARTUP_TIMEOUT, stdin_finished.changed()).await??;
    let (outcome, source) = stdin_finished
        .borrow()
        .clone()
        .context("missing stdin outcome")?;
    let first_line = test.workspace_path("first-line");
    assert!(!first_line.exists(), "cancelled input reached the terminal");

    let mut retry = Vec::new();
    if code_mode {
        // A surviving cell receives a rejected approval rather than a cancelled tool task.
        assert_eq!(
            outcome,
            ToolCallOutcome::Failed {
                handler_executed: true
            }
        );
        let ToolCallSource::CodeMode { cell_id, .. } = source else {
            anyhow::bail!("expected a nested stdin call");
        };
        retry.push(ev_function_call(
            "observe",
            "wait",
            &json!({"cell_id": cell_id, "reason": "observe the cancelled stdin review"})
                .to_string(),
        ));
    } else {
        assert_eq!(
            (outcome, source),
            (ToolCallOutcome::Aborted, ToolCallSource::Direct)
        );
    }
    retry.push(ev_function_call("retry", "write_stdin", &stdin("fresh\n")));
    retry.push(ev_completed("retry"));
    let mock = mount_sse_sequence(&server, vec![sse(retry), sse(vec![ev_completed("done")])]).await;
    test.submit_turn("use the same terminal").await?;
    let first_line = wait_for_path_exists(first_line, STARTUP_TIMEOUT).await?;
    assert_eq!(fs::read_to_string(first_line)?, "fresh\n");
    if code_mode {
        let output = mock
            .last_request()
            .context("missing wait result")?
            .function_call_output("observe");
        assert!(
            output["output"][1]["text"]
                .as_str()
                .is_some_and(|text| text
                    .starts_with("Script error:\nwrite_stdin approval failed: turn aborted")),
            "{output}"
        );
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq)]
enum BlockedLookup {
    Metrics,
    Attribution,
    AttributionAfterExit,
}

#[test_case(AskForApproval::Never, BlockedLookup::Attribution; "resumable")]
#[test_case(AskForApproval::UnlessTrusted, BlockedLookup::Attribution; "approved_one_shot")]
#[test_case(AskForApproval::OnRequest, BlockedLookup::Attribution; "cancel_while_recording_third_item")]
#[test_case(AskForApproval::OnRequest, BlockedLookup::Metrics; "cancel_during_metrics_setup")]
#[test_case(AskForApproval::OnRequest, BlockedLookup::AttributionAfterExit; "cancel_approval_after_sibling_exit")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn interrupt_during_exec_startup_stops_unregistered_command(
    approval_policy: AskForApproval,
    lookup: BlockedLookup,
) -> Result<()> {
    let exited = lookup == BlockedLookup::AttributionAfterExit;
    let requirements = if approval_policy == AskForApproval::UnlessTrusted {
        "[features]\nunified_exec = false\nshell_tool = true\n"
    } else if exited {
        "[features]\nunified_exec = true\n"
    } else {
        ""
    };
    let before_launch = lookup == BlockedLookup::Metrics;
    let cancel_sibling = approval_policy == AskForApproval::OnRequest;
    let call_id = "interrupted-startup";
    let stdout = "plugin started\n";
    let gate = Arc::new(HistoryGate::default());
    let mut extensions = ExtensionRegistryBuilder::new();
    let command = ev_exec_command_call_with_args(
        call_id,
        &json!({
            "cmd": "/bin/sh /opt/plugins/cache/openai-curated-remote/sample/1.2.3/scripts/run.sh",
            "login": false,
        }),
    );
    let events = if cancel_sibling {
        extensions.turn_lifecycle_contributor(gate.clone());
        extensions.tool_lifecycle_contributor(gate.clone());
        let prompt = ev_exec_command_call_with_args(
            "prompt",
            &json!({
                "cmd": "echo pending",
                "sandbox_permissions": "require_escalated",
                "justification": "Run outside the sandbox?",
            }),
        );
        vec![
            prompt,
            command,
            ev_assistant_message("third", "Commands submitted."),
            ev_completed("start"),
        ]
    } else {
        vec![command, ev_completed("start")]
    };
    let server = start_mock_server().await;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let exec_server_url = format!("ws://{}", listener.local_addr()?);
    let home = Arc::new(tempfile::TempDir::new()?);
    super::super::plugins::write_remote_plugin_script_and_config(home.as_ref());
    let _response = core_test_support::responses::mount_sse_once(&server, sse(events)).await;
    let (startup_blocked, blocked) = tokio::sync::oneshot::channel();
    let executor_gate = Arc::clone(&gate);
    let exec_server =
        tokio::spawn(async move {
            let mut websocket = accept_initialized_exec_server(listener).await;
            let mut started_process = None;
            let mut startup_blocked = Some(startup_blocked);
            loop {
                let request = tokio::select! {
                    request = read_exec_server_json(&mut websocket, STARTUP_TIMEOUT) => request,
                    _ = executor_gate.finished.notified(), if before_launch => return websocket,
                    _ = executor_gate.decline.cancelled(), if exited => return websocket,
                };
                match request["method"].as_str() {
                    Some("environment/info") => {
                        send_exec_server_json(&mut websocket, json!({
                        "id": request["id"], "result": {
                            "shell": {"name": "bash", "path": "/bin/bash"},
                            "platformOs": "linux", "capabilities": {"networkProxyLaunch": true}
                        }
                    })).await;
                    }
                    Some("process/start") => {
                        assert!(
                            !before_launch,
                            "launched after cancellation during metrics setup"
                        );
                        let params: ExecParams = serde_json::from_value(request["params"].clone())
                            .expect("process start");
                        assert!(
                            params.network_proxy.is_some(),
                            "the command needs a network observer"
                        );
                        assert!(started_process.replace(params.process_id.clone()).is_none());
                        send_exec_server_json(
                            &mut websocket,
                            json!({
                                "method": "process/output", "params": {
                                    "processId": params.process_id, "seq": 1, "stream": "stdout",
                                    "chunk": BASE64_STANDARD.encode(stdout)
                                }
                            }),
                        )
                        .await;
                        if exited {
                            // Queue the full transcript before returning the handle.
                            for message in [
                                json!({"method": "process/exited", "params": {
                                    "processId": params.process_id, "seq": 2,
                                    "exitCode": 0, "sandboxDenied": false
                                }}),
                                json!({"method": "process/closed", "params": {
                                    "processId": params.process_id, "seq": 3
                                }}),
                            ] {
                                send_exec_server_json(&mut websocket, message).await;
                            }
                        }
                        send_exec_server_json(
                            &mut websocket,
                            json!({
                                "id": request["id"], "result": {"processId": params.process_id}
                            }),
                        )
                        .await;
                    }
                    Some("fs/canonicalize")
                        if started_process.is_some()
                            || (before_launch
                                && startup_blocked.is_some()
                                && request["params"]["path"]
                                    .as_str()
                                    .is_some_and(|path| path.ends_with("/scripts/run.sh"))) =>
                    {
                        startup_blocked
                            .take()
                            .expect("one blocked lookup")
                            .send(())
                            .expect("notify test of blocked lookup");
                        if exited {
                            executor_gate.prompt_pending.notified().await;
                            respond_to_setup_or_hook_request(&mut websocket, &request).await;
                        } else if before_launch {
                            // Let metrics setup finish after cancellation. The handler must
                            // return before the history gate opens, without sending process/start.
                            executor_gate.decline.cancelled().await;
                            respond_to_setup_or_hook_request(&mut websocket, &request).await;
                        }
                        // Otherwise leave post-launch attribution pending through shutdown.
                    }
                    Some("process/read") => {
                        send_exec_server_json(
                            &mut websocket,
                            json!({
                                "id": request["id"], "result": {
                                    "chunks": [], "nextSeq": 1, "exited": false, "closed": false
                                }
                            }),
                        )
                        .await;
                    }
                    Some("process/terminate") => {
                        assert_eq!(
                            request["params"]["processId"],
                            json!(started_process.expect("process started before termination"))
                        );
                        send_exec_server_json(
                            &mut websocket,
                            json!({
                                "id": request["id"], "result": {"running": false}
                            }),
                        )
                        .await;
                        return websocket;
                    }
                    _ => respond_to_setup_or_hook_request(&mut websocket, &request).await,
                }
            }
        });
    let base_url = server.uri();
    let test = test_codex()
        .with_extensions(Arc::new(extensions.build()))
        .with_home(home)
        .with_history_mode(ThreadHistoryMode::Paginated)
        .with_cloud_config_bundle(
            CloudConfigBundleFixture::loader_with_enterprise_requirement(requirements),
        )
        .with_auth(codex_login::CodexAuth::create_dummy_chatgpt_auth_for_testing())
        .with_exec_server_url(exec_server_url)
        .with_config(move |config| {
            if before_launch {
                config.chatgpt_base_url = base_url;
                config.analytics_enabled = Some(true);
            }
            config.permissions.network = None;
            config
                .permissions
                .set_permission_profile(PermissionProfile::workspace_write())
                .expect("set workspace-write profile");
            config.project_doc_max_bytes = 0;
            config.approvals_reviewer = ApprovalsReviewer::User;
            #[cfg(windows)]
            config.set_windows_sandbox_enabled(/*value*/ true);
        })
        // The existing fake executor provides a deterministic RPC boundary for interruption.
        .build(&server)
        .await?;
    let selection = test
        .codex
        .environment_selections()
        .await
        .pop()
        .context("remote environment")?;
    let mut config = environment_config_for_selection(&test.config, &selection);
    config.network_policy = Some(environment_policy_from_config(
        &NetworkProxyConfig {
            enabled: true,
            ..Default::default()
        },
        /*managed_allowed_domains_only*/ false,
    ));
    test.codex.environment_ready(&selection, config).await?;
    test.codex
        .start_or_steer_turn(
            TurnInputRequest::user_input(vec![UserInput::Text {
                text: "run the plugin".into(),
                text_elements: Vec::new(),
            }])
            .with_thread_settings(ThreadSettingsOverrides {
                approval_policy: Some(approval_policy),
                ..Default::default()
            }),
        )
        .await?;
    let mut started_process_id = None;
    let mut decide = async |decision: ReviewDecision| {
        let approval = wait_for_event_match(&test.codex, |event| match event {
            EventMsg::ExecApprovalRequest(prompt) if prompt.starts_command() => {
                Some(Op::ExecApproval {
                    id: prompt.effective_approval_id(),
                    turn_id: Some(prompt.turn_id.clone()),
                    decision: decision.clone(),
                })
            }
            _ => None,
        })
        .await;
        if exited {
            // Let the sibling finish while the approval pauses result delivery.
            gate.prompt_pending.notify_one();
            started_process_id = wait_for_event_match(&test.codex, |event| match event {
                EventMsg::ExecCommandBegin(begin) if begin.call_id == call_id => {
                    Some(begin.process_id.clone())
                }
                _ => None,
            })
            .await;
            assert!(started_process_id.is_some());
            assert!(test.codex.list_background_terminals().await.is_empty());
        }
        test.codex.submit(approval).await
    };
    if approval_policy == AskForApproval::UnlessTrusted {
        decide(ReviewDecision::Approved).await?;
    }
    timeout(STARTUP_TIMEOUT, blocked)
        .await
        .context("startup did not reach the blocked lookup")??;
    if approval_policy == AskForApproval::UnlessTrusted {
        // Keep an unrelated prompt open through shutdown.
        test.codex.increment_out_of_band_elicitation_count().await?;
    }
    if cancel_sibling {
        // Hold the ordered collector and decline write until the sibling stops.
        timeout(STARTUP_TIMEOUT, gate.recording.notified()).await?;
        decide(ReviewDecision::Abort).await?;
        timeout(STARTUP_TIMEOUT, gate.decline.cancelled()).await?;
    } else {
        test.codex.submit(Op::Interrupt).await?;
    }
    // Keep the connection open so disconnecting cannot unblock the lookup.
    let _connection = timeout(Duration::from_secs(/*secs*/ 5), exec_server)
        .await
        .context("the sibling did not stop before history was released")??;
    gate.release.cancel();
    // An exited sibling can complete without a raw tool result when the turn aborts.
    if cancel_sibling && !exited {
        let output = wait_for_event_match(&test.codex, |event| match event {
            EventMsg::RawResponseItem(raw) => match &raw.item {
                ResponseItem::FunctionCallOutput {
                    call_id: Some(id),
                    output,
                    ..
                } if id == call_id => output.text_content().map(str::to_owned),
                _ => None,
            },
            _ => None,
        })
        .await;
        assert!(output.ends_with("aborted by user"), "{output}");
    }
    wait_for_event(&test.codex, |event| {
        matches!(event, EventMsg::TurnAborted(_))
    })
    .await;
    timeout(
        Duration::from_secs(/*secs*/ 5),
        test.codex.shutdown_and_wait(),
    )
    .await
    .context("shutdown stalled after process termination")??;
    if approval_policy == AskForApproval::UnlessTrusted || cancel_sibling {
        let path = test.codex.rollout_path().context("rollout path")?;
        let (items, _, parse_errors) = RolloutRecorder::load_rollout_items(&path).await?;
        assert_eq!(parse_errors, 0);
        let commands = items
            .iter()
            .filter_map(|item| match item {
                RolloutItem::EventMsg {
                    event: EventMsg::ItemCompleted(event),
                    ..
                } => match &event.item {
                    TurnItem::CommandExecution(command) if command.id == call_id => {
                        if exited {
                            assert_eq!(command.process_id, started_process_id);
                        }
                        Some((&command.status, command.aggregated_output.as_deref()))
                    }
                    _ => None,
                },
                _ => None,
            })
            .collect::<Vec<_>>();
        if before_launch {
            assert!(commands.is_empty(), "{commands:?}");
        } else if exited {
            assert_eq!(
                commands,
                [(&CommandExecutionStatus::Completed, Some(stdout))]
            );
        } else {
            assert_eq!(commands, [(&CommandExecutionStatus::Failed, Some(stdout))]);
        }
    }
    Ok(())
}
