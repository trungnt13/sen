//! Exercises origin-bound approval replies through real WebSocket workers.

use super::*;
use crate::app::app_server_requests::BufferedServerRequest;
use crate::app_event::AppEvent;
use crate::app_server_session::AppServerSession;
use crate::app_server_session::ThreadParamsMode;
use crate::chatwidget::tests::helpers::set_active_cell;
use crate::history_cell;
use codex_app_server_client::AppServerEvent;
use codex_app_server_protocol::JSONRPCMessage;
use codex_app_server_protocol::JSONRPCResponse;
use codex_app_server_protocol::ToolRequestUserInputParams;
use codex_app_server_protocol::ToolRequestUserInputResponse;
use codex_protocol::ThreadId;
use futures::SinkExt;
use futures::StreamExt;
use pretty_assertions::assert_eq;
use serde_json::json;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::Duration;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;

async fn connection() -> color_eyre::Result<(
    AppServerSession,
    mpsc::UnboundedReceiver<JSONRPCMessage>,
    JoinHandle<color_eyre::Result<()>>,
)> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = crate::resolve_remote_addr(&format!("ws://{}", listener.local_addr()?))?;
    let (observed, receiver) = mpsc::unbounded_channel();
    let task = tokio::spawn(async move {
        let (stream, _) = listener.accept().await?;
        let mut socket = tokio_tungstenite::accept_async(stream).await?;
        while let Some(frame) = socket.next().await {
            let Message::Text(text) = frame? else {
                continue;
            };
            let message: JSONRPCMessage = serde_json::from_str(&text)?;
            match message {
                JSONRPCMessage::Request(request) if request.method == "initialize" => {
                    socket
                        .send(Message::Text(
                            json!({"id":request.id,"result":{
                                "userAgent":"retained-reply-test","codexHome":std::env::temp_dir(),
                                "platformFamily":std::env::consts::FAMILY,
                                "platformOs":std::env::consts::OS
                            }})
                            .to_string()
                            .into(),
                        ))
                        .await?;
                }
                JSONRPCMessage::Notification(_) => {}
                message => observed.send(message)?,
            }
        }
        Ok(())
    });
    let client = crate::connect_remote_app_server(endpoint).await?;
    Ok((
        AppServerSession::new(
            crate::backend_id::BackendId::new(),
            client,
            ThreadParamsMode::Remote,
        ),
        receiver,
        task,
    ))
}

fn question_request(thread_id: ThreadId) -> ServerRequest {
    ServerRequest::ToolRequestUserInput {
        request_id: AppServerRequestId::Integer(7),
        params: ToolRequestUserInputParams {
            thread_id: thread_id.to_string(),
            turn_id: "turn".into(),
            item_id: "question".into(),
            questions: Vec::new(),
            is_blocking: true,
            auto_resolution_ms: None,
        },
    }
}

fn answer_question() -> AppCommand {
    AppCommand::user_input_answer(
        AppServerRequestId::Integer(7),
        ToolRequestUserInputResponse {
            answers: Default::default(),
        },
    )
}

#[tokio::test]
async fn direct_and_buffered_colliding_ids_reply_on_their_origin() -> color_eyre::Result<()> {
    let (mut app, _events, _ops) = crate::app::tests::make_test_app_with_channels().await;
    let (direct_server, mut direct_replies, direct_task) = connection().await?;
    let (mut buffered_server, mut buffered_replies, buffered_task) = connection().await?;
    let direct_thread = ThreadId::new();
    let buffered_thread = ThreadId::new();
    app.primary_thread_id = Some(direct_thread);
    app.bind_thread_view(Some(direct_thread));
    app.ensure_thread_channel(direct_thread);
    app.ensure_thread_channel(buffered_thread);
    app.threads
        .overview
        .dispatched_requests
        .entry(buffered_thread)
        .or_default();

    app.handle_app_server_event(
        &direct_server,
        AppServerEvent::ServerRequest(Box::new(question_request(direct_thread))),
    )
    .await;
    app.handle_app_server_event(
        &buffered_server,
        AppServerEvent::ServerRequest(Box::new(question_request(buffered_thread))),
    )
    .await;

    app.submit_thread_op(&mut buffered_server, direct_thread, answer_question())
        .await?;
    app.primary_thread_id = Some(buffered_thread);
    app.bind_thread_view(Some(buffered_thread));
    app.replay_agents_overview_requests(&direct_server, buffered_thread)
        .await;
    app.submit_thread_op(&mut buffered_server, buffered_thread, answer_question())
        .await?;

    assert_eq!(
        timeout(Duration::from_secs(/*secs*/ 5), direct_replies.recv()).await?,
        Some(JSONRPCMessage::Response(JSONRPCResponse {
            id: AppServerRequestId::Integer(7),
            result: json!({"answers":{}})
        }))
    );
    assert_eq!(
        timeout(Duration::from_secs(/*secs*/ 5), buffered_replies.recv()).await?,
        Some(JSONRPCMessage::Response(JSONRPCResponse {
            id: AppServerRequestId::Integer(7),
            result: json!({"answers":{}})
        }))
    );
    direct_server.shutdown().await?;
    buffered_server.shutdown().await?;
    direct_task.await??;
    buffered_task.await??;
    Ok(())
}

#[tokio::test]
async fn closed_origin_consumes_reply_without_falling_through() -> color_eyre::Result<()> {
    let (mut app, _events, _ops) = crate::app::tests::make_test_app_with_channels().await;
    let (original, _replies, task) = connection().await?;
    let thread = ThreadId::new();
    let request = BufferedServerRequest::new(question_request(thread), &original.request_handle());
    app.threads
        .pending_app_server_requests
        .note_buffered_request(&request);
    app.enqueue_thread_request(thread, request.request).await?;
    original.shutdown().await?;
    task.await??;

    assert!(
        app.try_resolve_app_server_request(thread, &answer_question(),)
            .await?
    );
    assert!(
        app.threads.thread_event_channels[&thread]
            .store
            .lock()
            .await
            .pending_replay_requests()
            .is_empty()
    );
    Ok(())
}

#[tokio::test]
async fn only_the_live_question_gets_a_reply_and_history() -> color_eyre::Result<()> {
    let (mut app, _tui, mut events) = crate::app::tests::make_routed_test_app().await?;
    let (server, mut replies, task) = connection().await?;
    let thread = ThreadId::new();
    app.bind_thread_view(Some(thread));
    // An MCP call can ask for approval after its activity has started.
    let call = history_cell::new_active_mcp_tool_call(
        "same-item".into(),
        history_cell::McpInvocation {
            server: "search".into(),
            environment_id: None,
            tool: "find".into(),
            arguments: None,
        },
        /*animations_enabled*/ false,
    );
    set_active_cell(&mut app.chat_widget, Box::new(call));
    let pending = &mut app.threads.pending_app_server_requests;
    for id in [8, 9] {
        let request = ServerRequest::ToolRequestUserInput {
            request_id: AppServerRequestId::Integer(id),
            params: ToolRequestUserInputParams {
                thread_id: thread.to_string(),
                turn_id: "turn".into(),
                item_id: "same-item".into(),
                questions: Vec::new(),
                is_blocking: true,
                auto_resolution_ms: None,
            },
        };
        pending.note_buffered_request(&BufferedServerRequest::new(
            request,
            &server.request_handle(),
        ));
    }
    pending
        .resolve_notification(&thread.to_string(), &AppServerRequestId::Integer(8))
        .unwrap();
    let answer = |id| AppCommand::UserInputAnswer {
        id: AppServerRequestId::Integer(id),
        response: ToolRequestUserInputResponse {
            answers: HashMap::new(),
        },
    };
    // Ignore initial widget updates before verifying the stale reply sends nothing.
    while events.try_recv().is_ok() {}
    assert!(
        app.try_resolve_app_server_request(thread, &answer(/*id*/ 8))
            .await?
    );
    assert!(events.try_recv().is_err());
    assert!(
        app.try_resolve_app_server_request(thread, &answer(/*id*/ 9))
            .await?
    );
    let AppEvent::ThreadViewEvent { view_id, event } = events.try_recv()? else {
        panic!("expected a result addressed to the answering editor");
    };
    assert_eq!(&view_id, app.chat_widget.view_id());
    assert!(matches!(*event, AppEvent::InsertHistoryCell(_)));
    assert!(
        app.chat_widget
            .active_cell_transcript_lines(/*width*/ 80)
            .is_some()
    );
    assert_eq!(
        timeout(Duration::from_secs(/*secs*/ 5), replies.recv()).await?,
        Some(JSONRPCMessage::Response(JSONRPCResponse {
            id: AppServerRequestId::Integer(9),
            result: json!({"answers": {}})
        }))
    );
    server.shutdown().await?;
    task.await??;
    Ok(())
}
