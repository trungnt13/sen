//! Exercises on-demand memory reads through app-server without prompt injection.

use anyhow::Result;
use app_test_support::MockResponsesConfig;
use app_test_support::TestAppServer;
use codex_app_server_protocol::ThreadMemoryReadResponse;
use codex_app_server_protocol::ThreadStartParams;
use codex_app_server_protocol::ThreadStartResponse;
use codex_app_server_protocol::TurnCompletedNotification;
use codex_app_server_protocol::TurnStartParams;
use codex_app_server_protocol::TurnStatus;
use codex_app_server_protocol::UserInput;
use codex_features::Feature;
use core_test_support::responses::ev_assistant_message;
use core_test_support::responses::ev_completed;
use core_test_support::responses::ev_response_created;
use core_test_support::responses::mount_sse_once;
use core_test_support::responses::sse;
use core_test_support::responses::start_mock_server;
use pretty_assertions::assert_eq;
use serde_json::json;
use tempfile::TempDir;

#[tokio::test]
async fn memory_read_returns_active_summary_without_injecting_it() -> Result<()> {
    for use_memories in [true, false] {
        let server = start_mock_server().await;
        let home = TempDir::new()?;
        MockResponsesConfig::new(&server.uri())
            .enable_feature(Feature::MemoryTool)
            .write(home.path())?;
        for (directory, marker) in [
            ("memories", "legacy-only-marker"),
            ("memories_v2", "v2-only-marker"),
        ] {
            tokio::fs::create_dir_all(home.path().join(directory)).await?;
            tokio::fs::write(
                home.path().join(directory).join("memory_summary.md"),
                format!("v1\n{marker}\n"),
            )
            .await?;
        }
        let mock = mount_sse_once(
            &server,
            sse(vec![
                ev_response_created("response"),
                ev_assistant_message("message", "Done"),
                ev_completed("response"),
            ]),
        )
        .await;
        let mut app = TestAppServer::builder()
            .with_codex_home(home.path())
            .build_initialized()
            .await?;
        let config = std::collections::HashMap::from([
            ("memories.generate_memories".to_string(), json!(false)),
            ("memories.use_memories".to_string(), json!(use_memories)),
        ]);
        let start = app
            .send_thread_start_request_with_auto_env(ThreadStartParams {
                // Skip background consolidation so it cannot consume the read test's response.
                ephemeral: Some(true),
                config: Some(config),
                ..Default::default()
            })
            .await?;
        let response: ThreadStartResponse = app.read_response(start).await?;
        let summary_request = app
            .send_raw_request(
                "thread/memory/read",
                Some(json!({ "threadId": response.thread.id })),
            )
            .await?;
        let summary: ThreadMemoryReadResponse = app.read_response(summary_request).await?;
        assert_eq!(
            summary,
            ThreadMemoryReadResponse {
                summary: use_memories.then(|| "v1\nv2-only-marker\n".to_string()),
            }
        );
        app.send_turn_start_request(TurnStartParams {
            thread_id: response.thread.id.clone(),
            input: vec![UserInput::Text {
                text: "Use my memory preferences".to_string(),
                text_elements: Vec::new(),
            }],
            ..Default::default()
        })
        .await?;
        let completed: TurnCompletedNotification = app.read_notification("turn/completed").await?;
        assert_eq!(completed.turn.status, TurnStatus::Completed);
        let request = mock.single_request();
        assert!(!request.body_contains_text("v2-only-marker"));
        assert!(!request.body_contains_text("legacy-only-marker"));

        tokio::fs::remove_file(home.path().join("memories_v2/memory_summary.md")).await?;
        let summary_request = app
            .send_raw_request(
                "thread/memory/read",
                Some(json!({ "threadId": response.thread.id })),
            )
            .await?;
        let summary: ThreadMemoryReadResponse = app.read_response(summary_request).await?;
        assert_eq!(summary, ThreadMemoryReadResponse { summary: None });
    }
    Ok(())
}
