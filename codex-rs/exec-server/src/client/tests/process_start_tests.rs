use super::*;
use crate::ExecParams;
use codex_exec_server_protocol::EXEC_METHOD;
use codex_exec_server_protocol::EXEC_TERMINATE_METHOD;
use pretty_assertions::assert_eq;
use test_case::test_case;

#[test_case(false; "before_start_response")]
#[test_case(true; "after_start_response_with_lost_termination")]
#[tokio::test]
async fn abandoned_process_start_unregisters_and_cleans_up(
    after_receipt: bool,
) -> anyhow::Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("listener should bind");
    let websocket_url = format!("ws://{}", listener.local_addr().expect("listener address"));
    let (start_seen_tx, start_seen_rx) = oneshot::channel();
    let (finish_start_tx, finish_start_rx) = oneshot::channel();
    let server = tokio::spawn(async move {
        let mut websocket = accept_websocket(&listener).await;
        complete_websocket_initialize(&mut websocket, "p", Default::default()).await;
        let JSONRPCMessage::Request(start) = read_jsonrpc_websocket(&mut websocket).await else {
            panic!("expected process start request");
        };
        assert_eq!(start.method, EXEC_METHOD);
        start_seen_tx.send(()).expect("start should be observed");
        finish_start_rx.await.expect("start should be released");
        write_jsonrpc_websocket(
            &mut websocket,
            JSONRPCMessage::Response(JSONRPCResponse {
                id: start.id,
                result: serde_json::json!({"processId": "pending-start"}),
            }),
        )
        .await;
        let JSONRPCMessage::Request(mut terminate) = read_jsonrpc_websocket(&mut websocket).await
        else {
            panic!("expected process terminate request");
        };
        assert_eq!(terminate.method, EXEC_TERMINATE_METHOD);
        assert_eq!(
            terminate.params,
            Some(serde_json::json!({"processId": "pending-start"}))
        );
        if after_receipt {
            drop(websocket);
            websocket = accept_websocket(&listener).await;
            complete_websocket_initialize(&mut websocket, "p", Some("p")).await;
            let JSONRPCMessage::Request(retry) = read_jsonrpc_websocket(&mut websocket).await
            else {
                panic!("expected process terminate retry");
            };
            assert_eq!(retry.method, terminate.method);
            assert_eq!(retry.params, terminate.params);
            terminate = retry;
        }
        write_jsonrpc_websocket(
            &mut websocket,
            JSONRPCMessage::Response(JSONRPCResponse {
                id: terminate.id,
                result: serde_json::json!({"running": true}),
            }),
        )
        .await;
    });

    let client = LazyRemoteExecServerClient::new(
        ExecServerTransportParams::websocket_url(websocket_url, Duration::from_secs(1)),
        HttpClientFactory::new(OutboundProxyPolicy::ReqwestDefault),
    )
    .get()
    .await
    .expect("client should connect");
    let process_id = ProcessId::from("pending-start");
    let start_client = client.clone();
    let start_process_id = process_id.clone();
    let start = tokio::spawn(async move {
        let params = ExecParams {
            metadata: Default::default(),
            process_id: start_process_id,
            argv: vec!["true".to_string()],
            cwd: PathUri::from_host_native_path(std::env::current_dir().expect("cwd"))
                .expect("cwd URI"),
            shell_snapshot: None,
            env_policy: None,
            env: Default::default(),
            tty: false,
            pipe_stdin: false,
            arg0: None,
            sandbox: None,
            enforce_managed_network: false,
            managed_network: None,
            network_proxy: None,
        };
        start_client
            .start_process(params, crate::ExecStartOptions::default())
            .await
    });
    start_seen_rx.await.expect("start should be observed");
    assert!(client.inner.get_session(&process_id).is_some());

    let pending_start = if after_receipt {
        finish_start_tx.send(()).expect("start should be released");
        start.await??.abandon_start().await;
        None
    } else {
        start.abort();
        assert!(start.await.is_err_and(|error| error.is_cancelled()));
        Some(finish_start_tx)
    };
    assert!(client.inner.get_session(&process_id).is_none());

    if let Some(pending_start) = pending_start {
        pending_start.send(()).expect("start should be released");
    }
    server.await.expect("server task should finish");
    Ok(())
}
