//! Exercises interruption while remote process startup is pending.

use super::accept_initialized_exec_server;
use super::read_exec_server_json;
use super::send_exec_server_json;
use anyhow::Context;
use anyhow::Result;
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use codex_exec_server::ExecParams;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::Op;
use codex_protocol::protocol::ThreadHistoryMode;
use core_test_support::responses::ev_completed;
use core_test_support::responses::ev_exec_command_call_with_args;
use core_test_support::responses::sse;
use core_test_support::responses::start_mock_server;
use core_test_support::startup::STARTUP_TIMEOUT;
use core_test_support::test_codex::test_codex;
use core_test_support::wait_for_event;
use pretty_assertions::assert_eq;
use serde_json::Value;
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_tungstenite::WebSocketStream;

async fn respond_to_setup_or_hook_request(
    websocket: &mut WebSocketStream<TcpStream>,
    request: &Value,
) {
    let result = match request["method"].as_str() {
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn interrupt_during_exec_startup_stops_unregistered_command() -> Result<()> {
    let call_id = "interrupted-startup";
    let stdout = "plugin started\n";
    let events = vec![
        ev_exec_command_call_with_args(
            call_id,
            &json!({
                "cmd": "/bin/sh /opt/plugins/cache/openai-curated-remote/sample/1.2.3/scripts/run.sh",
                "login": false,
            }),
        ),
        ev_completed("start"),
    ];
    let server = start_mock_server().await;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let exec_server_url = format!("ws://{}", listener.local_addr()?);
    let home = Arc::new(tempfile::TempDir::new()?);
    super::super::plugins::write_remote_plugin_script_and_config(home.as_ref());
    let _response = core_test_support::responses::mount_sse_once(&server, sse(events)).await;
    let (startup_blocked, blocked) = tokio::sync::oneshot::channel();
    let exec_server = tokio::spawn(async move {
        let mut websocket = accept_initialized_exec_server(listener).await;
        let mut started_process = None;
        let mut startup_blocked = Some(startup_blocked);
        loop {
            let request = read_exec_server_json(&mut websocket, STARTUP_TIMEOUT).await;
            match request["method"].as_str() {
                Some("environment/info") => {
                    send_exec_server_json(
                        &mut websocket,
                        json!({
                            "id": request["id"], "result": {
                                "shell": {"name": "bash", "path": "/bin/bash"},
                                "platformOs": "linux"
                            }
                        }),
                    )
                    .await;
                }
                Some("process/start") => {
                    let params: ExecParams =
                        serde_json::from_value(request["params"].clone()).expect("process start");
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
                    send_exec_server_json(
                        &mut websocket,
                        json!({
                            "id": request["id"], "result": {"processId": params.process_id}
                        }),
                    )
                    .await;
                }
                Some("fs/canonicalize") if started_process.is_some() => {
                    startup_blocked
                        .take()
                        .expect("one blocked lookup")
                        .send(())
                        .expect("notify test of blocked lookup");
                    // Leave post-launch attribution pending through shutdown.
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
    let test = test_codex()
        .with_home(home)
        .with_history_mode(ThreadHistoryMode::Paginated)
        .with_auth(codex_login::CodexAuth::create_dummy_chatgpt_auth_for_testing())
        .with_exec_server_url(exec_server_url)
        .with_config(|config| config.project_doc_max_bytes = 0)
        .build(&server)
        .await?;
    test.start_text_turn("run the plugin").await?;
    timeout(STARTUP_TIMEOUT, blocked)
        .await
        .context("startup did not reach the blocked lookup")??;
    test.codex.submit(Op::Interrupt).await?;
    // Keep the connection open so disconnecting cannot unblock the lookup.
    let _connection = timeout(Duration::from_secs(/*secs*/ 5), exec_server)
        .await
        .context("the command did not stop after interruption")??;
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
    Ok(())
}
