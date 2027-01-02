//! App-level orchestration tests for the TUI.

#[path = "tests/conversation_width_tests.rs"]
mod conversation_width_tests;

#[path = "tests/copy_mode_tests.rs"]
mod copy_mode_tests;

#[path = "tests/mcp_login_tests.rs"]
mod mcp_login_tests;

#[path = "tests/math_interruption_tests.rs"]
mod math_interruption_tests;
#[path = "tests/security_setup_tests.rs"]
mod security_setup_tests;

#[path = "tests/advanced_reasoning_tests.rs"]
mod advanced_reasoning_tests;
#[path = "tests/agents_navigation_tests.rs"]
mod agents_navigation_tests;
#[path = "tests/backend_banner_fallback_tests.rs"]
mod backend_banner_fallback_tests;
#[path = "tests/backend_banner_recovery_tests.rs"]
mod backend_banner_recovery_tests;
#[path = "tests/backend_banner_startup_tests.rs"]
mod backend_banner_startup_tests;
#[path = "tests/background_exit_tests.rs"]
mod background_exit_tests;
#[path = "tests/background_task_defaults_tests.rs"]
mod background_task_defaults_tests;
#[path = "tests/browsing_pagination_tests.rs"]
mod browsing_pagination_tests;
#[path = "tests/buffered_replay.rs"]
mod buffered_replay;
#[path = "tests/command_auth_daybreak_tests.rs"]
mod command_auth_daybreak;
#[path = "tests/config_toggles_tests.rs"]
mod config_toggles_tests;
#[path = "tests/connector_policy.rs"]
mod connector_policy;
#[path = "tests/disconnect_tests.rs"]
mod disconnect;
#[path = "tests/external_writer_fork_tests.rs"]
mod external_writer_fork_tests;
#[path = "tests/fork_workspace_roots_tests.rs"]
mod fork_workspace_roots_tests;
#[path = "tests/fresh_sparkle_tests.rs"]
mod fresh_sparkle_tests;
#[path = "tests/home_cleanup_tests.rs"]
mod home_cleanup_tests;
#[path = "tests/key_chords.rs"]
mod key_chords;
#[path = "tests/local_command_scroll_tests.rs"]
mod local_command_scroll_tests;
#[path = "tests/luna_reserve_recovery_tests.rs"]
mod luna_reserve_recovery_tests;
#[path = "tests/marketplace_upgrade_tests.rs"]
mod marketplace_upgrade_tests;
#[path = "tests/mcp_startup.rs"]
mod mcp_startup;
#[path = "tests/misalignment_policy_tests.rs"]
mod misalignment_policy;
mod model_catalog;
#[path = "tests/model_defaults_tests.rs"]
mod model_defaults;
#[path = "tests/pagination_completion_tests.rs"]
mod pagination_completion_tests;
#[path = "tests/projectless_tests.rs"]
mod projectless_tests;
#[path = "tests/quick_dials_tests.rs"]
mod quick_dials_tests;
#[path = "tests/thread_switch_redraw_tests.rs"]
mod thread_switch_redraw_tests;
#[path = "tests/unavailable_commands_tests.rs"]
mod unavailable_commands;
#[path = "tests/view_routing_tests.rs"]
mod view_routing_tests;
pub(super) use view_routing_tests::make_routed_test_app;

#[path = "tests/backend_sessions_tests.rs"]
mod backend_sessions;
#[path = "tests/history_hydration_tests.rs"]
mod history_hydration_tests;
mod plugin_catalog;
mod rate_limits;
mod realtime_requests;
mod realtime_start;
#[path = "tests/reasoning_resume_tests.rs"]
mod reasoning_resume_tests;
#[path = "tests/recap_generation_tests.rs"]
mod recap_generation;
#[path = "tests/resume_shutdown_tests.rs"]
mod resume_shutdown_tests;
mod safety_buffering;
#[cfg(not(windows))]
pub(super) use safety_buffering::wait_for_turn_completed;
#[path = "tests/saved_chat_loading_tests.rs"]
mod saved_chat_loading;
#[path = "tests/session_lifecycle_requests.rs"]
mod session_lifecycle_requests;
#[path = "tests/side_chat_policy_tests.rs"]
mod side_chat_policy_tests;
#[path = "tests/sidebar_chooser_hover_tests.rs"]
mod sidebar_chooser_hover_tests;
#[path = "tests/sidebar_file_path_tests.rs"]
mod sidebar_file_path_tests;
mod startup;
#[path = "tests/startup_frame_tests.rs"]
mod startup_frame_tests;
#[path = "tests/startup_warnings_tests.rs"]
mod startup_warnings_tests;
#[path = "tests/stream_animation_tests.rs"]
mod stream_animation_tests;
#[path = "tests/streaming_interleave_e2e.rs"]
mod streaming_interleave_e2e;
#[path = "tests/thread_usage.rs"]
mod thread_usage;
#[path = "tests/transcript_composer.rs"]
mod transcript_composer;
#[path = "tests/transcript_selection.rs"]
mod transcript_selection;
#[path = "tests/turn_submission.rs"]
mod turn_submission;
#[path = "tests/user_verification_routes_tests.rs"]
mod user_verification_routes;
#[path = "tests/worktree_background_terminals_tests.rs"]
mod worktree_background_terminals_tests;

use super::agent_navigation::AgentPickerThreadVisibility;
use super::owned_transcript::tests::buffer_text;
use super::owned_transcript::tests::mouse;
use super::test_support::enable_side_retention;
use super::test_support::side_frame;
use super::*;
use crate::app_backtrack::BacktrackSelection;
use crate::app_backtrack::nth_user_position;
use crate::app_backtrack::user_count;
use crate::app_event::HistoryBatchEntryResponse;
use crate::app_server_session::user_message_submission::ActiveTurnSteerRace;
use crate::app_server_session::user_message_submission::active_turn_not_steerable_turn_error;
use crate::app_server_session::user_message_submission::active_turn_steer_race;
use crate::clipboard_copy::worker::PasteSource;
use crate::test_support::boxed_future;
use codex_app_server_protocol::ThreadItem;

async fn drain_managed_worktree_start(app: &mut App, server: &mut AppServerSession) {
    if let Some((mode, name)) = app.pending_start_managed_worktree.take() {
        app.start_managed_worktree(server, mode, name).await;
    }
}
use codex_utils_absolute_path::test_support::PathExt;

use crate::chatwidget::ChatWidgetInit;
use crate::chatwidget::create_initial_user_message;
use crate::chatwidget::tests::helpers::normalize_snapshot_paths;
use crate::chatwidget::tests::helpers::normalize_working_snapshot;
use crate::chatwidget::tests::helpers::render_bottom_popup;
use crate::chatwidget::tests::helpers::set_active_cell;
use crate::chatwidget::tests::make_chatwidget_manual_with_sender;
use crate::chatwidget::tests::set_chatgpt_auth;
use crate::chatwidget::tests::set_fast_mode_test_catalog;
use crate::file_search::FileSearchManager;
use crate::goal_files;
use crate::history_cell::AgentMarkdownCell;
use crate::history_cell::AgentMessageCell;
use crate::history_cell::HistoryCell;
use crate::history_cell::PlainHistoryCell;
use crate::history_cell::UserHistoryCell;
use crate::history_cell::new_session_info;
use crate::multi_agents::AgentPickerThreadEntry;
use crate::multi_agents::SubAgentActivityDisplay;
use assert_matches::assert_matches;

use crate::app_command::AppCommand as Op;
use crate::app_event::ConsolidationScrollbackReflow;
use crate::legacy_core::config::ConfigBuilder;
use crate::legacy_core::config::ConfigOverrides;
use crate::legacy_core::config::PermissionProfileSnapshot;
use codex_app_server_client::AppServerPath;
use codex_app_server_protocol::AgentMessageDeltaNotification;
use codex_app_server_protocol::AskForApproval;
use codex_app_server_protocol::FileChangeRequestApprovalParams;
use codex_app_server_protocol::FileUpdateChange;
use codex_app_server_protocol::ItemStartedNotification;
use codex_app_server_protocol::JSONRPCErrorError;
use codex_app_server_protocol::McpServerElicitationRequest;
use codex_app_server_protocol::McpServerElicitationRequestParams;
use codex_app_server_protocol::McpServerStartupState;
use codex_app_server_protocol::McpServerStatusUpdatedNotification;
use codex_app_server_protocol::NonSteerableTurnKind as AppServerNonSteerableTurnKind;
use codex_app_server_protocol::PatchChangeKind;
use codex_app_server_protocol::RequestId as AppServerRequestId;
use codex_app_server_protocol::ServerNotification;
use codex_app_server_protocol::ServerRequest;
use codex_app_server_protocol::Thread;
use codex_app_server_protocol::ThreadArchivedNotification;
use codex_app_server_protocol::ThreadAttachmentOperation;
use codex_app_server_protocol::ThreadAttachmentUpdatedNotification;
use codex_app_server_protocol::ThreadClosedNotification;
use codex_app_server_protocol::ThreadItemPayload;
use codex_app_server_protocol::ThreadSettings;
use codex_app_server_protocol::ThreadSettingsUpdatedNotification;
use codex_app_server_protocol::ThreadStartedNotification;
use codex_app_server_protocol::ThreadTokenUsage;
use codex_app_server_protocol::ThreadTokenUsageUpdatedNotification;
use codex_app_server_protocol::ThreadUnarchivedNotification;
use codex_app_server_protocol::TokenUsageBreakdown;
use codex_app_server_protocol::ToolRequestUserInputParams;
use codex_app_server_protocol::Turn;
use codex_app_server_protocol::TurnCompletedNotification;
use codex_app_server_protocol::TurnError as AppServerTurnError;
use codex_app_server_protocol::TurnStartedNotification;
use codex_app_server_protocol::TurnStatus;
use codex_app_server_protocol::UserInput;
use codex_app_server_protocol::UserInput as AppServerUserInput;
use codex_app_server_protocol::WarningNotification;
use codex_history::RolloutItem;
use codex_models_manager::test_support::construct_model_info_offline_for_tests;
use codex_models_manager::test_support::get_model_offline_for_tests;
use codex_otel::SessionTelemetry;
use codex_protocol::ThreadId;
use codex_protocol::config_types::CollaborationMode;
use codex_protocol::config_types::CollaborationModeMask;
use codex_protocol::config_types::ModeKind;
use codex_protocol::config_types::SandboxMode;
use codex_protocol::config_types::ServiceTier;
use codex_protocol::config_types::Settings;
use codex_protocol::models::ActivePermissionProfile;
use codex_protocol::models::PermissionProfile;
use codex_protocol::openai_models::MODEL_SPECIALTY_CYBER;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::MAX_THREAD_GOAL_OBJECTIVE_CHARS;
use codex_protocol::protocol::MultiAgentVersion;
use codex_protocol::protocol::SessionMeta;
use codex_protocol::protocol::SessionSource as RolloutSessionSource;
use codex_protocol::protocol::SubAgentSource;
use codex_protocol::protocol::TurnCompleteEvent;
use codex_protocol::protocol::TurnStartedEvent;
use codex_protocol::user_input::TextElement;
use codex_utils_absolute_path::AbsolutePathBuf;
use crossterm::event::KeyModifiers;
use insta::assert_snapshot;
use pretty_assertions::assert_eq;
use ratatui::buffer::Buffer;
use ratatui::prelude::Line;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use tempfile::tempdir;
use tokio::time;
use tokio_util::task::AbortOnDropHandle;

macro_rules! assert_app_snapshot {
    ($name:expr, $value:expr $(,)?) => {
        insta::with_settings!({snapshot_path => "../snapshots"}, {
            assert_snapshot!($name, $value);
        });
    };
}

fn test_absolute_path(path: &str) -> AbsolutePathBuf {
    AbsolutePathBuf::try_from(PathBuf::from(path)).expect("absolute test path")
}

#[tokio::test]
async fn pasted_text_normalizes_mixed_line_endings_at_app_boundary() -> Result<()> {
    let mut app = make_test_app().await;
    let mut app_server = start_config_write_test_app_server(&app).await?;
    let mut tui = crate::tui::test_support::make_test_tui()?;

    app.handle_tui_event(
        &mut tui,
        &mut app_server,
        TuiEvent::Paste("line1\r\nline2\rline3\nline4".to_string()),
    )
    .await?;

    assert_snapshot!(app.chat_widget.composer_text_with_pending(), @r"
    line1
    line2
    line3
    line4
    ");

    Ok(())
}

#[tokio::test]
async fn program_status_acknowledges_deliberate_mouse_events() -> Result<()> {
    use crate::terminal_program_status::ProgramStatus;
    use crossterm::event::MouseButton;
    use crossterm::event::MouseEvent;
    use crossterm::event::MouseEventKind;

    let mut app = make_test_app().await;
    let mut app_server = start_config_write_test_app_server(&app).await?;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    let thread_id = ThreadId::new();
    for (turn_status, expected) in [
        (TurnStatus::Completed, ProgramStatus::Done),
        (TurnStatus::Failed, ProgramStatus::Error),
    ] {
        for kind in [
            MouseEventKind::Down(MouseButton::Left),
            MouseEventKind::Drag(MouseButton::Left),
            MouseEventKind::Up(MouseButton::Left),
            MouseEventKind::ScrollUp,
            MouseEventKind::ScrollDown,
        ] {
            app.chat_widget.handle_server_notification(
                turn_started_notification(thread_id, "result"),
                /*replay_kind*/ None,
            );
            app.chat_widget.handle_server_notification(
                turn_completed_notification(thread_id, "result", turn_status.clone()),
                /*replay_kind*/ None,
            );
            let before = app.chat_widget.desired_program_status();
            let mut mouse = MouseEvent {
                kind: MouseEventKind::Moved,
                column: 1,
                row: 1,
                modifiers: KeyModifiers::NONE,
            };
            app.handle_tui_event(&mut tui, &mut app_server, TuiEvent::Mouse(mouse))
                .await?;
            let after_hover = app.chat_widget.desired_program_status();
            mouse.kind = kind;
            app.handle_tui_event(&mut tui, &mut app_server, TuiEvent::Mouse(mouse))
                .await?;
            assert_eq!(
                [
                    before,
                    after_hover,
                    app.chat_widget.desired_program_status()
                ],
                [expected, expected, ProgramStatus::Idle],
                "after {turn_status:?}, {kind:?}",
            );
        }
    }
    app_server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn duplicate_named_resume_renders_error_without_replacing_current_session() -> Result<()> {
    let (mut app, mut app_event_rx, _op_rx) = make_test_app_with_channels().await;
    let label = format!("duplicate-{}", ThreadId::new());
    let runtime = codex_state::StateRuntime::init(
        app.config.sqlite.clone(),
        app.config.model_provider_id.clone(),
    )
    .await
    .map_err(std::io::Error::other)?;
    runtime
        .mark_backfill_complete(/*last_watermark*/ None)
        .await
        .map_err(std::io::Error::other)?;
    let mut thread_ids = Vec::new();
    for _ in 0..2 {
        let filename_ts = "2025-02-01T10-00-00";
        let timestamp = "2025-02-01T10:00:00Z";
        let thread_id = app_test_support::create_fake_rollout(
            app.config.codex_home.as_path(),
            filename_ts,
            timestamp,
            &label,
            Some(&app.config.model_provider_id),
            /*git_info*/ None,
        )
        .expect("materialized rollout should be created");
        let path = app_test_support::rollout_path(
            app.config.codex_home.as_path(),
            filename_ts,
            &thread_id,
        );
        let thread_id = ThreadId::from_string(&thread_id)?;
        thread_ids.push(thread_id);
        let created_at =
            chrono::DateTime::parse_from_rfc3339(timestamp)?.with_timezone(&chrono::Utc);
        let mut metadata = codex_state::ThreadMetadataBuilder::new(
            thread_id,
            path.to_path_buf(),
            created_at,
            serde_json::from_value(serde_json::json!("cli"))?,
        )
        .build(&app.config.model_provider_id);
        metadata.title = label.clone();
        metadata.first_user_message = Some(label.clone());
        metadata.preview = Some(label.clone());
        runtime
            .upsert_thread(&metadata)
            .await
            .map_err(std::io::Error::other)?;
    }

    let current = ThreadId::new();
    app.bind_thread_view(Some(current));
    app.transcript_cells = vec![plain_line_cell("Existing conversation")];
    let mut app_server = crate::start_embedded_app_server_for_picker(&app.config).await?;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    app.handle_event(
        &mut tui,
        &mut app_server,
        AppEvent::ResumeSessionByIdOrName(label.clone()),
    )
    .await?;
    while let Ok(event) = app_event_rx.try_recv() {
        if let AppEvent::InsertHistoryCell(cell) = event {
            app.transcript_cells.push(Arc::from(cell));
        }
    }
    let rendered = app
        .render_transcript_lines_for_reflow(/*width*/ 80)
        .lines
        .iter()
        .map(rendered_line_text)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        thread_ids
            .iter()
            .all(|id| rendered.contains(&id.to_string()))
    );
    let rendered = thread_ids
        .iter()
        .fold(rendered.replace(&label, "duplicate-label"), |text, id| {
            text.replace(&id.to_string(), "<session UUID>")
        });
    assert_app_snapshot!("duplicate_named_resume_error", rendered);
    assert_eq!(app.active_thread_id(), Some(current));
    app_server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn chat_widget_frame_reuses_active_cell_height_across_frame_passes() {
    #[derive(Debug)]
    struct CountingHistoryCell {
        desired_height_calls: Arc<AtomicUsize>,
    }

    impl HistoryCell for CountingHistoryCell {
        fn display_lines(&self, _width: u16) -> Vec<Line<'static>> {
            vec![Line::from("active cell")]
        }

        fn raw_lines(&self) -> Vec<Line<'static>> {
            vec![Line::from("active cell")]
        }

        fn desired_height(&self, _width: u16) -> u16 {
            self.desired_height_calls.fetch_add(1, Ordering::Relaxed);
            1
        }
    }

    let mut app = make_test_app().await;
    let desired_height_calls = Arc::new(AtomicUsize::new(0));
    set_active_cell(
        &mut app.chat_widget,
        Box::new(CountingHistoryCell {
            desired_height_calls: Arc::clone(&desired_height_calls),
        }),
    );
    let width = 80;
    app.with_chat_widget_frame(
        width,
        app.inline_backdrop_width(width),
        |desired_height, chat_widget, _| {
            let area = Rect::new(/*x*/ 0, /*y*/ 0, width, desired_height);
            let mut buffer = Buffer::empty(area);

            chat_widget.render(area, &mut buffer);
            assert!(chat_widget.cursor_pos(area).is_some());
            let _ = chat_widget.cursor_style(area);
        },
    );

    assert_eq!(desired_height_calls.load(Ordering::Relaxed), 1);
}

pub(super) async fn next_thread_settings_updated(
    app_server: &mut AppServerSession,
    thread_id: ThreadId,
) -> ThreadSettingsUpdatedNotification {
    for _ in 0..20 {
        let event = time::timeout(
            std::time::Duration::from_secs(/*secs*/ 2),
            app_server.next_event(),
        )
        .await
        .expect("app-server should emit an event")
        .expect("app-server event stream should remain open");
        if let codex_app_server_client::AppServerEvent::ServerNotification(notification) =
            event.event
            && let ServerNotification::ThreadSettingsUpdated(notification) = *notification
            && notification.thread_id == thread_id.to_string()
        {
            return notification;
        }
    }
    panic!("expected ThreadSettingsUpdated for thread {thread_id}");
}

#[tokio::test]
async fn handle_mcp_inventory_result_respects_origin_thread() {
    let mut app = make_test_app().await;
    app.transcript_cells
        .push(Arc::new(history_cell::new_mcp_inventory_loading(
            /*animations_enabled*/ false,
        )));

    app.handle_mcp_inventory_result(
        Ok(vec![McpServerStatus {
            environment_id: None,
            server_capabilities: None,
            tool_list_meta: None,
            tools_error: None,
            name: "docs".to_string(),
            runtime_status: None,
            plugin_id: None,
            http_origin: None,
            http_url: None,
            server_info: None,
            tools: HashMap::new(),
            resources: Vec::new(),
            resource_templates: Vec::new(),
            auth_status: codex_app_server_protocol::McpAuthStatus::Unsupported,
        }]),
        McpServerStatusDetail::ToolsAndAuthOnly,
        /*thread_id*/ None,
    );

    assert_eq!(app.transcript_cells.len(), 0);

    app.bind_thread_view(Some(ThreadId::new()));
    app.transcript_cells
        .push(Arc::new(history_cell::new_mcp_inventory_loading(
            /*animations_enabled*/ false,
        )));

    app.handle_mcp_inventory_result(
        Ok(Vec::new()),
        McpServerStatusDetail::ToolsAndAuthOnly,
        Some(ThreadId::new()),
    );

    assert_eq!(app.transcript_cells.len(), 1);
}

#[test]
fn bypass_hook_trust_startup_warning_snapshot() {
    let rendered = lines_to_single_string(
        &history_cell::new_warning_event(
            "`--dangerously-bypass-hook-trust` is enabled. Enabled hooks may run without review for this invocation."
                .to_string(),
        )
        .transcript_lines(/*width*/ 80),
    );

    assert_app_snapshot!("bypass_hook_trust_startup_warning", rendered);
}

#[tokio::test]
#[serial_test::serial]
async fn external_editor_writable_directory_rejected_snapshot() -> Result<()> {
    struct RestoreVisual(Option<std::ffi::OsString>);

    impl Drop for RestoreVisual {
        fn drop(&mut self) {
            match self.0.take() {
                Some(value) => unsafe { std::env::set_var("VISUAL", value) },
                None => unsafe { std::env::remove_var("VISUAL") },
            }
        }
    }

    let (mut app, mut app_event_rx, _op_rx) = make_test_app_with_channels().await;
    let codex_home = app.chat_widget.config_ref().codex_home.clone();
    let fallback_home = dirs::home_dir()
        .expect("home directory")
        .join(".codex")
        .abs();
    let workspace_codex_home = app.chat_widget.config_ref().cwd.join(".codex");
    let permission_profile = PermissionProfile::workspace_write_with(
        &[codex_home, fallback_home, workspace_codex_home],
        codex_protocol::permissions::NetworkSandboxPolicy::Restricted,
        /*exclude_tmpdir_env_var*/ true,
        /*exclude_slash_tmp*/ true,
    );
    app.chat_widget
        .set_permission_profile_from_session_snapshot(PermissionProfileSnapshot::legacy(
            permission_profile,
        ))?;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    let restore_visual = RestoreVisual(std::env::var_os("VISUAL"));
    unsafe { std::env::set_var("VISUAL", "editor") };

    app.launch_external_editor(&mut tui).await;
    drop(restore_visual);

    let cell = match app_event_rx.try_recv() {
        Ok(AppEvent::InsertHistoryCell(cell)) => cell,
        other => panic!("expected InsertHistoryCell event, got {other:?}"),
    };
    let rendered = lines_to_single_string(&cell.display_lines(/*width*/ 80));
    assert_app_snapshot!("external_editor_writable_directory_rejected", rendered);
    Ok(())
}

#[tokio::test]
async fn background_resolution_keeps_matching_foreground_user_input_visible() -> Result<()> {
    let (mut app, _app_event_rx, _op_rx) = make_test_app_with_channels().await;
    let app_server = crate::start_embedded_app_server_for_picker(&app.config).await?;
    let background_thread = ThreadId::new();
    let foreground_thread = ThreadId::new();
    let background_request = request_user_input_request(background_thread, "turn-1", "question");
    let foreground_request = request_user_input_request(foreground_thread, "turn-1", "question");
    app.enqueue_primary_thread_session(
        test_thread_session(foreground_thread, test_path_buf("/tmp/project")),
        Vec::new(),
    )
    .await?;
    app.threads
        .pending_app_server_requests
        .note_server_request(&background_request);
    app.threads
        .pending_app_server_requests
        .note_server_request(&foreground_request);
    app.handle_thread_event_now(ThreadBufferedEvent::Request(Box::new(foreground_request)));
    assert!(app.chat_widget.has_active_view());

    app.handle_app_server_event(
        &app_server,
        codex_app_server_client::AppServerEvent::ServerNotification(Box::new(
            ServerNotification::ServerRequestResolved(
                codex_app_server_protocol::ServerRequestResolvedNotification {
                    thread_id: background_thread.to_string(),
                    request_id: AppServerRequestId::Integer(2),
                },
            ),
        )),
    )
    .await;
    assert!(app.chat_widget.has_active_view());
    app_server.shutdown().await?;
    Ok(())
}

fn set_test_initial_prompt(app: &mut App, initial_prompt: String) {
    let config = app.config.clone();
    let model = get_model_offline_for_tests(config.model.as_deref());
    app.chat_widget = ChatWidget::new_with_app_event(ChatWidgetInit {
        requires_openai_auth: true,
        local_settings: app.local_settings.clone(),
        config,
        frame_requester: crate::tui::FrameRequester::test_dummy(),
        app_event_tx: app.app_event_tx.clone(),
        workspace_command_runner: None,
        initial_user_message: create_initial_user_message(
            Some(initial_prompt),
            Vec::new(),
            Vec::new(),
        ),
        enhanced_keys_supported: false,
        has_chatgpt_account: false,
        has_codex_backend_auth: false,
        model_catalog: app.model_catalog.clone(),
        feedback: codex_feedback::CodexFeedback::new(),
        is_first_run: false,
        status_account_display: None,
        initial_plan_type: None,
        model: Some(model),
        startup_tooltip_override: None,
        status_line_invalid_items_warned: app.status_line_invalid_items_warned.clone(),
        terminal_title_invalid_items_warned: app.terminal_title_invalid_items_warned.clone(),
        session_telemetry: app.session_telemetry.clone(),
    });
}

#[tokio::test]
async fn enqueue_primary_thread_session_replays_turns_before_initial_prompt_submit() -> Result<()> {
    let (mut app, mut app_event_rx, _op_rx) = make_test_app_with_channels().await;
    let thread_id = ThreadId::new();
    let initial_prompt = "follow-up after replay".to_string();
    set_test_initial_prompt(&mut app, initial_prompt.clone());

    app.enqueue_primary_thread_session(
        test_thread_session(thread_id, test_path_buf("/tmp/project")),
        vec![test_turn(
            "turn-1",
            TurnStatus::Completed,
            vec![ThreadItemPayload::UserMessage {
                id: "user-1".to_string(),
                client_id: None,
                content: vec![AppServerUserInput::Text {
                    text: "earlier prompt".to_string(),
                    text_elements: Vec::new(),
                }],
            }],
        )],
    )
    .await?;

    let mut saw_replayed_answer = false;
    let mut saw_optimistic_prompt = false;
    let mut submitted_items = None;
    while let Ok(event) = app_event_rx.try_recv() {
        match event {
            AppEvent::InsertHistoryCell(cell) => {
                let transcript = lines_to_single_string(&cell.transcript_lines(/*width*/ 80));
                saw_replayed_answer |= transcript.contains("earlier prompt");
                saw_optimistic_prompt |= transcript.contains(&initial_prompt);
            }
            AppEvent::SubmitThreadOp {
                thread_id: op_thread_id,
                op: Op::UserTurn { items, .. },
            } => {
                assert_eq!(op_thread_id, thread_id);
                submitted_items = Some(items);
            }
            AppEvent::CodexOp(Op::UserTurn { items, .. }) => {
                assert!(
                    saw_optimistic_prompt,
                    "expected optimistic prompt before turn submission"
                );
                submitted_items = Some(items);
            }
            _ => {}
        }
    }
    assert!(
        saw_replayed_answer,
        "expected replayed history before initial prompt submit"
    );
    assert_eq!(
        submitted_items,
        Some(vec![UserInput::Text {
            text: initial_prompt,
            text_elements: Vec::new(),
        }])
    );

    for expected in ["follow-up after replay", "earlier prompt"] {
        app.chat_widget.handle_key_event(KeyCode::Up.into());
        assert_eq!(app.chat_widget.composer_text_with_pending(), expected);
    }

    Ok(())
}

#[tokio::test]
async fn reset_thread_event_state_aborts_listener_tasks() {
    struct NotifyOnDrop(Option<tokio::sync::oneshot::Sender<()>>);

    impl Drop for NotifyOnDrop {
        fn drop(&mut self) {
            if let Some(tx) = self.0.take() {
                let _ = tx.send(());
            }
        }
    }

    let mut app = make_test_app().await;
    let thread_id = ThreadId::new();
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let (dropped_tx, dropped_rx) = tokio::sync::oneshot::channel();
    let handle = tokio::spawn(async move {
        let _notify_on_drop = NotifyOnDrop(Some(dropped_tx));
        let _ = started_tx.send(());
        std::future::pending::<()>().await;
    });
    app.threads
        .thread_event_listener_tasks
        .insert(thread_id, handle);
    app.threads.pending_server_profiles.insert(
        thread_id,
        PermissionProfileSelection {
            profile_id: "server-only".into(),
            approval_policy: None,
            approvals_reviewer: None,
            display_label: "server-only".into(),
        },
    );
    started_rx
        .await
        .expect("listener task should report it started");

    app.reset_thread_event_state().await;

    assert_eq!(app.threads.thread_event_listener_tasks.is_empty(), true);
    assert!(app.threads.pending_server_profiles.is_empty());
    time::timeout(Duration::from_millis(50), dropped_rx)
        .await
        .expect("timed out waiting for listener task abort")
        .expect("listener task drop notification should succeed");
}

#[tokio::test]
async fn history_lookup_response_is_routed_to_requesting_thread() -> Result<()> {
    let (mut app, mut app_event_rx, _op_rx) = make_test_app_with_channels().await;
    let thread_id = ThreadId::new();

    let local_home = tempfile::tempdir()?;
    app.local_settings.codex_home = AbsolutePathBuf::from_absolute_path(local_home.path())?;
    let history_config = codex_message_history::HistoryConfig::new(
        app.local_settings.codex_home.clone(),
        &app.local_settings.history,
    );
    codex_message_history::append_entry("local prompt", thread_id, &history_config).await?;
    let (log_id, _) = codex_message_history::history_metadata(&history_config).await;

    app.lookup_message_history_entry(thread_id, /*offset*/ 0, log_id)
        .await?;

    let app_event = tokio::time::timeout(Duration::from_secs(1), app_event_rx.recv())
        .await
        .expect("history lookup should emit an app event")
        .expect("app event channel should stay open");

    let AppEvent::ThreadHistoryEntryResponse {
        thread_id: routed_thread_id,
        event,
    } = app_event
    else {
        panic!("expected thread-routed history response");
    };
    assert_eq!(routed_thread_id, thread_id);
    assert_eq!(
        event,
        HistoryLookupResponse::Entry {
            offset: 0,
            log_id,
            entry: Some("local prompt".to_string()),
        }
    );

    let cursor = codex_message_history::HistoryBatchCursor::new(/*end_offset*/ 1);
    app.lookup_message_history_batch(thread_id, cursor, log_id)
        .await?;
    let app_event = tokio::time::timeout(Duration::from_secs(1), app_event_rx.recv())
        .await
        .expect("history batch lookup should emit an app event")
        .expect("app event channel should stay open");
    let AppEvent::ThreadHistoryEntryResponse {
        thread_id: routed_thread_id,
        event,
    } = app_event
    else {
        panic!("expected thread-routed history batch response");
    };
    assert_eq!(routed_thread_id, thread_id);
    assert_eq!(
        event,
        HistoryLookupResponse::Batch {
            cursor,
            log_id,
            entries: vec![HistoryBatchEntryResponse {
                offset: 0,
                entry: Some("local prompt".to_string()),
            }],
            next_older_cursor: None,
        }
    );

    Ok(())
}

#[tokio::test]
async fn active_thread_drain_yields_after_frame_deadline_without_dropping_events() -> Result<()> {
    let mut app = make_test_app().await;
    app.startup_protected_input_boundary = true;
    let thread_id = ThreadId::new();
    app.threads
        .thread_event_channels
        .insert(thread_id, ThreadEventChannel::new(/*capacity*/ 2));
    app.activate_thread_channel(thread_id).await;

    let first_event = token_usage_notification(thread_id, "turn-1", Some(100));
    let mut second_event = token_usage_notification(thread_id, "turn-1", Some(100));
    if let ServerNotification::ThreadTokenUsageUpdated(notification) = &mut second_event {
        notification.token_usage.total.output_tokens = 10;
        notification.token_usage.total.total_tokens = 15;
    }
    for event in [first_event, second_event] {
        app.enqueue_thread_notification(thread_id, event).await?;
    }

    let mut tui = crate::tui::test_support::make_test_tui()?;
    app.drain_active_thread_events_until(&mut tui, Instant::now())
        .await?;
    assert_eq!(
        app.chat_widget.token_usage(),
        crate::token_usage::TokenUsage {
            input_tokens: 4,
            cached_input_tokens: 1,
            cache_write_input_tokens: 0,
            output_tokens: 5,
            reasoning_output_tokens: 0,
            total_tokens: 10,
        }
    );
    assert!(
        app.has_queued_thread_events(),
        "an expired frame deadline should preserve queued notifications"
    );
    assert!(
        !app.has_queued_startup_protected_request(),
        "ordinary notifications left by the frame deadline must not block terminal input"
    );

    app.drain_active_thread_events(&mut tui).await?;
    assert!(
        !app.has_queued_thread_events(),
        "the next foreground frame should deliver the preserved notification"
    );
    assert_eq!(
        app.chat_widget.token_usage(),
        crate::token_usage::TokenUsage {
            input_tokens: 4,
            cached_input_tokens: 1,
            cache_write_input_tokens: 0,
            output_tokens: 10,
            reasoning_output_tokens: 0,
            total_tokens: 15,
        }
    );

    Ok(())
}

pub(super) async fn drain_app_events(
    app: &mut App,
    tui: &mut tui::Tui,
    server: &mut AppServerSession,
    events: &mut tokio::sync::mpsc::UnboundedReceiver<AppEvent>,
) -> Result<()> {
    while let Ok(event) = events.try_recv() {
        boxed_future!(app.handle_event(tui, server, event)).await?;
    }
    Ok(())
}

fn read_side_history(app: &mut App, tui: &mut tui::Tui, label: &str) -> Result<()> {
    app.transcript_cells = (0..64)
        .map(|row| plain_line_cell(format!("{label}-{row:02}")))
        .collect();
    app.refresh_owned_transcript(tui)?;
    app.jump_to_transcript_entry(/*index*/ 24);
    app.refresh_owned_transcript(tui)
}

#[tokio::test]
async fn selected_side_thread_close_is_handled_by_foreground_event_owner() -> Result<()> {
    let (mut app, mut events, _ops) = make_test_app_with_channels().await;
    app.config.features.enable(Feature::TuiWorkspace)?;
    app.local_settings.transcript_mode = crate::transcript_mode::TranscriptMode::Owned;
    let mut app_server = crate::start_embedded_app_server_for_picker(&app.config).await?;
    let primary = app_server.start_thread(&app.config).await?;
    let primary_thread_id = primary.session.thread_id;
    app.enqueue_primary_thread_session(primary.session, primary.turns)
        .await?;

    let side_thread_id = ThreadId::new();
    let mut side_channel = ThreadEventChannel::new(/*capacity*/ 1);
    side_channel.store.lock().await.set_session(
        test_thread_session(side_thread_id, app.config.cwd.to_path_buf()),
        Vec::new(),
    );
    side_channel
        .pending_events
        .push_back(ThreadBufferedEvent::Notification(Box::new(
            thread_closed_notification(side_thread_id),
        )));
    app.threads
        .thread_event_channels
        .insert(side_thread_id, side_channel);
    app.threads
        .side_threads
        .insert(side_thread_id, SideThreadState::new(primary_thread_id));

    let mut tui = crate::tui::test_support::make_test_tui()?;
    tui.set_owned_screen(/*owned*/ true)?;
    read_side_history(&mut app, &mut tui, "parent")?;
    app.select_agent_thread(&mut tui, &mut app_server, side_thread_id)
        .await?;
    assert_eq!(app.active_thread_id(), Some(side_thread_id));
    drain_app_events(&mut app, &mut tui, &mut app_server, &mut events).await?;
    let event = app
        .pop_active_thread_event()
        .expect("thread closure should remain queued for the foreground loop");
    app.handle_active_thread_event(&mut tui, &mut app_server, event)
        .await?;

    assert_eq!(app.active_thread_id(), Some(primary_thread_id));
    assert!(!app.threads.side_threads.contains_key(&side_thread_id));
    assert!(
        !app.threads
            .thread_event_channels
            .contains_key(&side_thread_id)
    );
    assert!(app.active_thread_channel().is_some());
    drain_app_events(&mut app, &mut tui, &mut app_server, &mut events).await?;
    app.refresh_owned_transcript(&mut tui)?;
    assert!(buffer_text(tui.terminal.previous_buffer()).contains("parent-24"));
    app_server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn replay_thread_snapshot_renders_only_retained_agent_message_deltas() {
    let (mut app, mut app_event_rx, _op_rx) = make_test_app_with_channels().await;
    let thread_id = ThreadId::new();
    let session = test_thread_session(thread_id, test_path_buf("/tmp/project"));
    app.threads.thread_event_channels.insert(
        thread_id,
        ThreadEventChannel::new_with_session(
            THREAD_EVENT_CHANNEL_CAPACITY,
            session.clone(),
            Vec::new(),
        ),
    );
    app.activate_thread_channel(thread_id).await;
    app.chat_widget.handle_thread_session(session);

    {
        let channel = app
            .threads
            .thread_event_channels
            .get(&thread_id)
            .expect("thread channel should exist");
        let mut store = channel.store.lock().await;
        for chunk in 0..65 {
            let marker = format!("chunk {chunk:02}");
            let text = format!("{marker}\n{}\n", "x".repeat(4096 - marker.len() - 2));
            store.push_notification(agent_message_delta_notification(
                thread_id,
                "turn-budget",
                "item-budget",
                &text,
            ));
        }
    }

    app.save_active_thread_state().await;
    let snapshot = app
        .snapshot_for_replay(thread_id)
        .await
        .expect("detached thread should reactivate for replay");
    app.replay_thread_snapshot(snapshot, /*resume_restored_queue*/ false);

    let mut rendered = Vec::new();
    loop {
        app.chat_widget.on_commit_tick();
        let mut inserted = false;
        while let Ok(event) = app_event_rx.try_recv() {
            if let AppEvent::InsertHistoryCell(cell) = event {
                rendered.push(lines_to_single_string(&cell.display_lines(/*width*/ 80)));
                inserted = true;
            }
        }
        if !inserted {
            break;
        }
    }
    if let Some(lines) = app.chat_widget.active_cell_transcript_lines(/*width*/ 80) {
        rendered.push(lines_to_single_string(&lines));
    }
    let markers = rendered
        .iter()
        .flat_map(|text| text.lines())
        .filter_map(|line| line.split_once("chunk "))
        .map(|(_, marker)| format!("chunk {}", marker.trim()))
        .collect::<Vec<_>>();

    assert_eq!(markers.len(), 64);
    assert_snapshot!(
        format!("{}\n{}", markers.first().expect("first marker"), markers.last().expect("last marker")),
        @r"
        chunk 01
        chunk 64
        "
    );
}

#[tokio::test]
async fn replay_thread_snapshot_restores_draft_and_queued_input() {
    let mut app = make_test_app().await;
    let thread_id = ThreadId::new();
    let session = test_thread_session(thread_id, test_path_buf("/tmp/project"));
    app.threads.thread_event_channels.insert(
        thread_id,
        ThreadEventChannel::new_with_session(
            THREAD_EVENT_CHANNEL_CAPACITY,
            session.clone(),
            Vec::new(),
        ),
    );
    app.activate_thread_channel(thread_id).await;
    app.chat_widget.handle_thread_session(session.clone());

    app.chat_widget
        .apply_external_edit("draft prompt".to_string());
    app.chat_widget.submit_user_message_with_mode(
        "queued follow-up".to_string(),
        CollaborationModeMask {
            name: "Default".to_string(),
            mode: None,
            model: None,
            reasoning_effort: None,
            developer_instructions: None,
        },
    );
    let expected_input_state = app
        .chat_widget
        .capture_thread_input_state()
        .expect("expected thread input state");

    app.save_active_thread_state().await;

    let snapshot = {
        let channel = app
            .threads
            .thread_event_channels
            .get(&thread_id)
            .expect("thread channel should exist");
        let mut store = channel.store.lock().await;
        assert_eq!(store.input_state, Some(expected_input_state));
        let mut notification = token_usage_notification(thread_id, "turn-background", Some(100));
        if let ServerNotification::ThreadTokenUsageUpdated(usage) = &mut notification {
            usage.output_tokens_per_second = Some(50.0);
        }
        store.push_notification(notification);
        store.snapshot()
    };

    let (chat_widget, _app_event_tx, _rx, mut new_op_rx) =
        make_chatwidget_manual_with_sender().await;
    app.chat_widget = chat_widget;
    let outgoing_thread_id = ThreadId::new();
    app.chat_widget.handle_thread_session(test_thread_session(
        outgoing_thread_id,
        test_path_buf("/tmp/outgoing-project"),
    ));
    app.chat_widget.handle_server_notification(
        turn_started_notification(outgoing_thread_id, "outgoing-turn"),
        /*replay_kind*/ None,
    );
    app.chat_widget
        .apply_external_edit("outgoing queued input".to_string());
    app.chat_widget
        .handle_key_event(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
    app.chat_widget
        .set_queue_autosend_suppressed(/*suppressed*/ true);
    app.chat_widget.handle_server_notification(
        turn_completed_notification(outgoing_thread_id, "outgoing-turn", TurnStatus::Completed),
        /*replay_kind*/ None,
    );
    app.chat_widget
        .set_queue_autosend_suppressed(/*suppressed*/ false);

    app.chat_widget.setup_status_line(
        vec![crate::bottom_pane::StatusLineItem::OutputTps],
        /*use_theme_colors*/ false,
    );
    app.replay_thread_snapshot(snapshot, /*resume_restored_queue*/ true);
    assert_eq!(
        app.chat_widget.status_line_text(),
        Some("50tps".to_string())
    );

    assert_eq!(app.chat_widget.composer_text_with_pending(), "draft prompt");
    assert!(app.chat_widget.queued_user_message_texts().is_empty());
    while let Ok(op) = new_op_rx.try_recv() {
        assert!(
            !matches!(op, Op::UserTurn { .. }),
            "draft-only replay should not auto-submit queued input"
        );
    }
}

#[tokio::test]
async fn replay_thread_snapshot_restores_the_matching_safety_buffer_prompt() {
    let (mut app, _app_event_rx, _op_rx) = make_test_app_with_channels().await;
    let thread_id = ThreadId::new();
    let session = test_thread_session(thread_id, test_path_buf("/tmp/project"));
    app.threads.thread_event_channels.insert(
        thread_id,
        ThreadEventChannel::new_with_session(
            THREAD_EVENT_CHANNEL_CAPACITY,
            session.clone(),
            Vec::new(),
        ),
    );
    app.activate_thread_channel(thread_id).await;
    app.chat_widget.handle_thread_session(session);
    let default_mode = CollaborationModeMask {
        name: "Default".to_string(),
        mode: None,
        model: None,
        reasoning_effort: None,
        developer_instructions: None,
    };
    app.chat_widget
        .submit_user_message_with_mode("buffered prompt A".to_string(), default_mode.clone());
    let expected_input_state = app
        .chat_widget
        .capture_thread_input_state()
        .expect("expected thread input state");

    app.save_active_thread_state().await;
    let snapshot = {
        let channel = app
            .threads
            .thread_event_channels
            .get(&thread_id)
            .expect("thread channel should exist");
        let store = channel.store.lock().await;
        assert_eq!(store.input_state, Some(expected_input_state.clone()));
        store.snapshot()
    };

    let (mut chat_widget, _app_event_tx, _rx, _op_rx) =
        boxed_future!(make_chatwidget_manual_with_sender()).await;
    chat_widget.handle_thread_session(test_thread_session(
        ThreadId::new(),
        test_path_buf("/tmp/other-project"),
    ));
    chat_widget.submit_user_message_with_mode("buffered prompt B".to_string(), default_mode);
    app.chat_widget = chat_widget;
    app.replay_thread_snapshot(snapshot, /*resume_restored_queue*/ false);

    assert_eq!(
        app.chat_widget.capture_thread_input_state(),
        Some(expected_input_state)
    );
}

#[tokio::test]
async fn active_turn_id_for_thread_uses_snapshot_turns() {
    let mut app = make_test_app().await;
    let thread_id = ThreadId::new();
    let session = test_thread_session(thread_id, test_path_buf("/tmp/project"));
    app.threads.thread_event_channels.insert(
        thread_id,
        ThreadEventChannel::new_with_session(
            THREAD_EVENT_CHANNEL_CAPACITY,
            session,
            vec![test_turn("turn-1", TurnStatus::InProgress, Vec::new())],
        ),
    );

    assert_eq!(
        app.active_turn_id_for_thread(thread_id).await,
        Some("turn-1".to_string())
    );
}

#[tokio::test]
async fn replayed_turn_complete_submits_restored_queued_follow_up() {
    let (mut app, _app_event_rx, _op_rx) = make_test_app_with_channels().await;
    let thread_id = ThreadId::new();
    let session = test_thread_session(thread_id, test_path_buf("/tmp/project"));
    app.configure_test_session(session.clone());
    app.chat_widget.handle_server_notification(
        turn_started_notification(thread_id, "turn-1"),
        /*replay_kind*/ None,
    );
    app.chat_widget.handle_server_notification(
        agent_message_delta_notification(thread_id, "turn-1", "agent-1", "streaming"),
        /*replay_kind*/ None,
    );
    app.chat_widget
        .apply_external_edit("queued follow-up".to_string());
    app.chat_widget
        .handle_key_event(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
    let input_state = app
        .chat_widget
        .capture_thread_input_state()
        .expect("expected queued follow-up state");

    let (chat_widget, _app_event_tx, _rx, mut new_op_rx) =
        make_chatwidget_manual_with_sender().await;
    app.chat_widget = chat_widget;
    app.configure_test_session(session.clone());
    while new_op_rx.try_recv().is_ok() {}
    app.replay_thread_snapshot(
        ThreadEventSnapshot {
            output_tps: None,
            inferred_session: false,
            delegated_turns: Vec::new(),
            session: None,
            turns: Vec::new(),
            events: vec![ThreadBufferedEvent::Notification(Box::new(
                turn_completed_notification(thread_id, "turn-1", TurnStatus::Completed),
            ))],
            active_reasoning_item: None,
            reasoning_state: Default::default(),
            latest_turn_id: None,
            input_state: Some(input_state),
        },
        /*resume_restored_queue*/ true,
    );

    match next_user_turn_op(&mut new_op_rx) {
        Op::UserTurn { items, .. } => assert_eq!(
            items,
            vec![UserInput::Text {
                text: "queued follow-up".to_string(),
                text_elements: Vec::new(),
            }]
        ),
        other => panic!("expected queued follow-up submission, got {other:?}"),
    }
}

#[tokio::test]
async fn replay_only_thread_keeps_restored_queue_visible() {
    let (mut app, _app_event_rx, _op_rx) = make_test_app_with_channels().await;
    let thread_id = ThreadId::new();
    let session = test_thread_session(thread_id, test_path_buf("/tmp/project"));
    app.threads.thread_event_channels.insert(
        thread_id,
        ThreadEventChannel::new_with_session(
            THREAD_EVENT_CHANNEL_CAPACITY,
            session.clone(),
            Vec::new(),
        ),
    );
    app.activate_thread_channel(thread_id).await;
    app.chat_widget.handle_thread_session(session.clone());
    app.chat_widget.handle_server_notification(
        turn_started_notification(thread_id, "turn-1"),
        /*replay_kind*/ None,
    );
    app.chat_widget.handle_server_notification(
        agent_message_delta_notification(thread_id, "turn-1", "agent-1", "streaming"),
        /*replay_kind*/ None,
    );
    app.chat_widget
        .apply_external_edit("queued follow-up".to_string());
    app.chat_widget
        .handle_key_event(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
    let mut input_state = app
        .chat_widget
        .capture_thread_input_state()
        .expect("expected queued follow-up state");
    input_state.reconnect_pending = true;

    let (chat_widget, _app_event_tx, _rx, mut new_op_rx) =
        make_chatwidget_manual_with_sender().await;
    app.chat_widget = chat_widget;
    app.chat_widget.handle_thread_session(session.clone());
    while new_op_rx.try_recv().is_ok() {}

    app.replay_thread_snapshot(
        ThreadEventSnapshot {
            output_tps: None,
            inferred_session: false,
            delegated_turns: Vec::new(),
            session: None,
            turns: Vec::new(),
            events: vec![ThreadBufferedEvent::Notification(Box::new(
                turn_completed_notification(thread_id, "turn-1", TurnStatus::Completed),
            ))],
            active_reasoning_item: None,
            reasoning_state: Default::default(),
            latest_turn_id: None,
            input_state: Some(input_state),
        },
        /*resume_restored_queue*/ false,
    );

    assert_eq!(
        app.chat_widget.queued_user_message_texts(),
        vec!["queued follow-up".to_string()]
    );
    assert!(
        new_op_rx.try_recv().is_err(),
        "replay-only threads should not auto-submit restored queue"
    );
}

#[tokio::test]
async fn replay_thread_snapshot_keeps_queue_when_running_state_only_comes_from_snapshot() {
    let (mut app, _app_event_rx, _op_rx) = make_test_app_with_channels().await;
    let thread_id = ThreadId::new();
    let session = test_thread_session(thread_id, test_path_buf("/tmp/project"));
    app.configure_test_session(session.clone());
    app.chat_widget.handle_server_notification(
        turn_started_notification(thread_id, "turn-1"),
        /*replay_kind*/ None,
    );
    app.chat_widget.handle_server_notification(
        agent_message_delta_notification(thread_id, "turn-1", "agent-1", "streaming"),
        /*replay_kind*/ None,
    );
    app.chat_widget
        .apply_external_edit("queued follow-up".to_string());
    app.chat_widget
        .handle_key_event(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
    let input_state = app
        .chat_widget
        .capture_thread_input_state()
        .expect("expected queued follow-up state");

    let (chat_widget, _app_event_tx, _rx, mut new_op_rx) =
        make_chatwidget_manual_with_sender().await;
    app.chat_widget = chat_widget;
    app.configure_test_session(session.clone());
    while new_op_rx.try_recv().is_ok() {}

    app.replay_thread_snapshot(
        ThreadEventSnapshot {
            output_tps: None,
            inferred_session: false,
            delegated_turns: Vec::new(),
            session: None,
            turns: Vec::new(),
            events: vec![],
            active_reasoning_item: None,
            reasoning_state: Default::default(),
            latest_turn_id: None,
            input_state: Some(input_state),
        },
        /*resume_restored_queue*/ true,
    );

    assert_eq!(
        app.chat_widget.queued_user_message_texts(),
        vec!["queued follow-up".to_string()]
    );
    assert!(
        new_op_rx.try_recv().is_err(),
        "restored queue should stay queued when replay did not prove the turn finished"
    );
}

#[tokio::test]
async fn replay_thread_snapshot_in_progress_turn_restores_running_queue_state() {
    let (mut app, _app_event_rx, _op_rx) = make_test_app_with_channels().await;
    let thread_id = ThreadId::new();
    let mut session = test_thread_session(thread_id, test_path_buf("/tmp/project"));
    session.system1_enabled = true;
    session.reasoning_effort = Some(ReasoningEffortConfig::High);
    app.chat_widget.local_settings.tui.status_line = Some(vec!["reasoning".into()]);
    app.chat_widget.handle_thread_session(session.clone());
    app.chat_widget.handle_server_notification(
        turn_started_notification(thread_id, "turn-1"),
        /*replay_kind*/ None,
    );
    app.chat_widget.handle_server_notification(
        agent_message_delta_notification(thread_id, "turn-1", "agent-1", "streaming"),
        /*replay_kind*/ None,
    );
    let captured = codex_app_server_protocol::ReasoningEffortUpdatedNotification {
        thread_id: thread_id.to_string(),
        turn_id: "turn-1".into(),
        reasoning_effort: Some(ReasoningEffortConfig::Low),
        system1: true,
    };
    app.chat_widget.handle_server_notification(
        ServerNotification::ReasoningEffortUpdated(captured.clone()),
        /*replay_kind*/ None,
    );
    assert_eq!(app.chat_widget.status_line_text(), Some("low·auto".into()));
    app.chat_widget
        .apply_external_edit("queued follow-up".to_string());
    app.chat_widget
        .handle_key_event(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
    assert!(app.chat_widget.capture_thread_input_state().is_some());

    app.bind_thread_view(Some(thread_id));
    {
        let channel = app.ensure_thread_channel(thread_id);
        let mut store = channel.store.lock().await;
        store.set_session(
            session.clone(),
            vec![test_turn("turn-1", TurnStatus::InProgress, Vec::new())],
        );
    }
    app.save_active_thread_state().await;
    let mut snapshot = {
        let channel = app
            .threads
            .thread_event_channels
            .get(&thread_id)
            .expect("live thread channel");
        let mut store = channel.store.lock().await;
        // The runtime capture remains after its notification is no longer in the replay buffer.
        store.rebase_buffer_after_session_refresh();
        assert_eq!(store.reasoning_state.captured_step, Some(captured.clone()));
        store.snapshot()
    };

    let (chat_widget, _app_event_tx, _rx, mut new_op_rx) =
        make_chatwidget_manual_with_sender().await;
    app.replace_chat_widget(chat_widget);
    app.chat_widget.local_settings.tui.status_line = Some(vec!["reasoning".into()]);
    app.chat_widget.handle_thread_session(session.clone());
    while new_op_rx.try_recv().is_ok() {}

    // This widget is already attached; replay must not issue session startup requests again.
    snapshot.session = None;
    app.replay_thread_snapshot(snapshot, /*resume_restored_queue*/ true);

    assert_eq!(
        app.chat_widget.queued_user_message_texts(),
        vec!["queued follow-up".to_string()]
    );
    assert!(
        new_op_rx.try_recv().is_err(),
        "restored queue should stay queued while replayed turn is still running"
    );
    assert_eq!(app.chat_widget.status_line_text(), Some("low·auto".into()));
    let other = test_thread_session(ThreadId::new(), test_path_buf("/tmp/other"));
    app.chat_widget.handle_thread_session(other);
    assert!(!app.chat_widget.status_line_text().unwrap().contains("low"));
}

#[tokio::test]
async fn replay_thread_snapshot_in_progress_turn_restores_running_state_without_input_state() {
    let (mut app, _app_event_rx, _op_rx) = make_test_app_with_channels().await;
    let thread_id = ThreadId::new();
    let session = test_thread_session(thread_id, test_path_buf("/tmp/project"));
    let (chat_widget, _app_event_tx, _rx, _new_op_rx) =
        boxed_future!(make_chatwidget_manual_with_sender()).await;
    app.replace_chat_widget(chat_widget);
    app.chat_widget.handle_thread_session(session);

    app.replay_thread_snapshot(
        ThreadEventSnapshot {
            output_tps: None,
            inferred_session: false,
            delegated_turns: Vec::new(),
            session: None,
            turns: vec![test_turn("turn-1", TurnStatus::InProgress, Vec::new())],
            events: Vec::new(),
            active_reasoning_item: None,
            reasoning_state: Default::default(),
            latest_turn_id: None,
            input_state: None,
        },
        /*resume_restored_queue*/ false,
    );

    assert!(app.chat_widget.is_task_running_for_test());
}

#[tokio::test]
async fn replay_thread_snapshot_does_not_submit_queue_before_replay_catches_up() {
    let (mut app, _app_event_rx, _op_rx) = make_test_app_with_channels().await;
    let thread_id = ThreadId::new();
    let session = test_thread_session(thread_id, test_path_buf("/tmp/project"));
    app.configure_test_session(session.clone());
    app.chat_widget.handle_server_notification(
        turn_started_notification(thread_id, "turn-1"),
        /*replay_kind*/ None,
    );
    app.chat_widget.handle_server_notification(
        agent_message_delta_notification(thread_id, "turn-1", "agent-1", "streaming"),
        /*replay_kind*/ None,
    );
    app.chat_widget
        .apply_external_edit("accepted steer".to_string());
    app.chat_widget
        .handle_key_event(KeyEvent::from(KeyCode::Enter));
    app.chat_widget
        .apply_external_edit("queued follow-up".to_string());
    app.chat_widget
        .handle_key_event(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
    let mut input_state = app
        .chat_widget
        .capture_thread_input_state()
        .expect("expected queued follow-up state");
    let client_id = input_state
        .pending_steers
        .front()
        .unwrap()
        .client_id
        .clone();
    input_state.reconnect_pending = true;

    let (chat_widget, _app_event_tx, _rx, mut new_op_rx) =
        make_chatwidget_manual_with_sender().await;
    app.chat_widget = chat_widget;
    app.configure_test_session(session.clone());
    while new_op_rx.try_recv().is_ok() {}

    app.replay_thread_snapshot(
        ThreadEventSnapshot {
            output_tps: None,
            inferred_session: false,
            delegated_turns: Vec::new(),
            session: None,
            turns: Vec::new(),
            events: vec![
                ThreadBufferedEvent::Notification(Box::new(ServerNotification::ItemCompleted(
                    codex_app_server_protocol::ItemCompletedNotification::new(
                        thread_id.to_string(),
                        "turn-1".into(),
                        ThreadItemPayload::UserMessage {
                            id: "accepted".into(),
                            client_id: Some(client_id),
                            content: vec![UserInput::Text {
                                text: "accepted steer".into(),
                                text_elements: Vec::new(),
                            }],
                        },
                        /*started_at_ms*/ None,
                        /*completed_at_ms*/ 0,
                    ),
                ))),
                ThreadBufferedEvent::Notification(Box::new(turn_completed_notification(
                    thread_id,
                    "turn-0",
                    TurnStatus::Completed,
                ))),
                ThreadBufferedEvent::Notification(Box::new(turn_started_notification(
                    thread_id, "turn-1",
                ))),
            ],
            active_reasoning_item: None,
            reasoning_state: Default::default(),
            latest_turn_id: None,
            input_state: Some(input_state),
        },
        /*resume_restored_queue*/ true,
    );

    assert!(
        new_op_rx.try_recv().is_err(),
        "queued follow-up should stay queued until the latest turn completes"
    );
    assert_eq!(
        app.chat_widget.queued_user_message_texts(),
        vec!["queued follow-up".to_string()]
    );

    app.chat_widget.handle_server_notification(
        turn_completed_notification(thread_id, "turn-1", TurnStatus::Completed),
        /*replay_kind*/ None,
    );

    match next_user_turn_op(&mut new_op_rx) {
        Op::UserTurn { items, .. } => assert_eq!(
            items,
            vec![UserInput::Text {
                text: "queued follow-up".to_string(),
                text_elements: Vec::new(),
            }]
        ),
        other => panic!("expected queued follow-up submission, got {other:?}"),
    }
}

#[tokio::test]
async fn replay_thread_snapshot_restores_pending_pastes_for_submit() {
    let (mut app, _app_event_rx, _op_rx) = make_test_app_with_channels().await;
    let thread_id = ThreadId::new();
    let session = test_thread_session(thread_id, test_path_buf("/tmp/project"));
    app.threads.thread_event_channels.insert(
        thread_id,
        ThreadEventChannel::new_with_session(
            THREAD_EVENT_CHANNEL_CAPACITY,
            session.clone(),
            Vec::new(),
        ),
    );
    app.activate_thread_channel(thread_id).await;
    app.chat_widget.handle_thread_session(session);

    let large = "x".repeat(1005);
    app.chat_widget.handle_paste(large.clone());
    app.chat_widget.handle_key_event(KeyCode::Char('!').into());
    let expected = format!("{large}!");
    let expected_input_state = app
        .chat_widget
        .capture_thread_input_state()
        .expect("expected thread input state");

    app.save_active_thread_state().await;

    let snapshot = {
        let channel = app
            .threads
            .thread_event_channels
            .get(&thread_id)
            .expect("thread channel should exist");
        let store = channel.store.lock().await;
        assert_eq!(store.input_state, Some(expected_input_state));
        store.snapshot()
    };

    let (chat_widget, _app_event_tx, _rx, mut new_op_rx) =
        make_chatwidget_manual_with_sender().await;
    app.chat_widget = chat_widget;
    app.replay_thread_snapshot(snapshot, /*resume_restored_queue*/ true);

    assert_eq!(app.chat_widget.composer_text_with_pending(), expected);

    app.chat_widget
        .handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));

    match next_user_turn_op(&mut new_op_rx) {
        Op::UserTurn { items, .. } => assert_eq!(
            items,
            vec![UserInput::Text {
                text: expected,
                text_elements: Vec::new(),
            }]
        ),
        other => panic!("expected restored paste submission, got {other:?}"),
    }
}

#[tokio::test]
async fn replay_thread_snapshot_restores_collaboration_mode_for_draft_submit() {
    let (mut app, _app_event_rx, _op_rx) = make_test_app_with_channels().await;
    let thread_id = ThreadId::new();
    let session = test_thread_session(thread_id, test_path_buf("/tmp/project"));
    app.configure_test_session(session.clone());
    app.chat_widget
        .set_reasoning_effort(Some(ReasoningEffortConfig::High));
    app.chat_widget
        .set_collaboration_mask(CollaborationModeMask {
            name: "Plan".to_string(),
            mode: Some(ModeKind::Plan),
            model: Some("gpt-restored".to_string()),
            reasoning_effort: Some(Some(ReasoningEffortConfig::High)),
            developer_instructions: None,
        });
    app.chat_widget
        .apply_external_edit("draft prompt".to_string());
    let input_state = app
        .chat_widget
        .capture_thread_input_state()
        .expect("expected draft input state");

    let (chat_widget, _app_event_tx, _rx, mut new_op_rx) =
        make_chatwidget_manual_with_sender().await;
    app.chat_widget = chat_widget;
    app.configure_test_session(session.clone());
    app.chat_widget
        .set_reasoning_effort(Some(ReasoningEffortConfig::Low));
    app.chat_widget
        .set_collaboration_mask(CollaborationModeMask {
            name: "Default".to_string(),
            mode: Some(ModeKind::Default),
            model: Some("gpt-replacement".to_string()),
            reasoning_effort: Some(Some(ReasoningEffortConfig::Low)),
            developer_instructions: None,
        });
    while new_op_rx.try_recv().is_ok() {}

    app.replay_thread_snapshot(
        ThreadEventSnapshot {
            output_tps: None,
            inferred_session: false,
            delegated_turns: Vec::new(),
            session: None,
            turns: Vec::new(),
            events: vec![],
            active_reasoning_item: None,
            reasoning_state: Default::default(),
            latest_turn_id: None,
            input_state: Some(input_state),
        },
        /*resume_restored_queue*/ true,
    );
    app.chat_widget
        .handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));

    match next_user_turn_op(&mut new_op_rx) {
        Op::UserTurn {
            items,
            model,
            effort,
            collaboration_mode,
            ..
        } => {
            assert_eq!(
                items,
                vec![UserInput::Text {
                    text: "draft prompt".to_string(),
                    text_elements: Vec::new(),
                }]
            );
            assert_eq!(model, "gpt-restored".to_string());
            assert_eq!(effort, Some(ReasoningEffortConfig::High));
            assert_eq!(
                collaboration_mode,
                Some(CollaborationMode {
                    mode: ModeKind::Plan,
                    settings: Settings {
                        model: "gpt-restored".to_string(),
                        reasoning_effort: Some(ReasoningEffortConfig::High),
                        developer_instructions: None,
                    },
                })
            );
        }
        other => panic!("expected restored draft submission, got {other:?}"),
    }
}

#[tokio::test]
async fn replay_thread_snapshot_restores_collaboration_mode_without_input() {
    let (mut app, _app_event_rx, _op_rx) = make_test_app_with_channels().await;
    let thread_id = ThreadId::new();
    let session = test_thread_session(thread_id, test_path_buf("/tmp/project"));
    app.configure_test_session(session.clone());
    app.chat_widget
        .set_reasoning_effort(Some(ReasoningEffortConfig::High));
    app.chat_widget
        .set_collaboration_mask(CollaborationModeMask {
            name: "Plan".to_string(),
            mode: Some(ModeKind::Plan),
            model: Some("gpt-restored".to_string()),
            reasoning_effort: Some(Some(ReasoningEffortConfig::High)),
            developer_instructions: None,
        });
    app.chat_widget
        .set_plan_mode_reasoning_effort(Some(ReasoningEffortConfig::High));
    let input_state = app
        .chat_widget
        .capture_thread_input_state()
        .expect("expected collaboration-only input state");

    let (chat_widget, _app_event_tx, _rx, _new_op_rx) =
        boxed_future!(make_chatwidget_manual_with_sender()).await;
    app.chat_widget = chat_widget;
    app.chat_widget
        .set_plan_mode_reasoning_effort(Some(ReasoningEffortConfig::Low));
    app.configure_test_session(session.clone());
    app.chat_widget
        .set_reasoning_effort(Some(ReasoningEffortConfig::Low));
    app.chat_widget
        .set_collaboration_mask(CollaborationModeMask {
            name: "Default".to_string(),
            mode: Some(ModeKind::Default),
            model: Some("gpt-replacement".to_string()),
            reasoning_effort: Some(Some(ReasoningEffortConfig::Low)),
            developer_instructions: None,
        });

    app.replay_thread_snapshot(
        ThreadEventSnapshot {
            output_tps: None,
            inferred_session: false,
            delegated_turns: Vec::new(),
            session: None,
            turns: Vec::new(),
            events: vec![],
            active_reasoning_item: None,
            reasoning_state: Default::default(),
            latest_turn_id: None,
            input_state: Some(input_state),
        },
        /*resume_restored_queue*/ true,
    );

    assert_eq!(
        app.chat_widget.active_collaboration_mode_kind(),
        ModeKind::Plan
    );
    assert_eq!(app.chat_widget.current_model(), "gpt-restored");
    assert_eq!(
        app.chat_widget.current_reasoning_effort(),
        Some(ReasoningEffortConfig::High)
    );
    for _ in 0..2 {
        app.chat_widget
            .handle_key_event(KeyEvent::from(KeyCode::BackTab));
    }
    assert_eq!(
        app.chat_widget.current_reasoning_effort(),
        Some(ReasoningEffortConfig::High)
    );
}

#[tokio::test]
async fn replayed_interrupted_turn_restores_queued_input_to_composer() {
    let (mut app, _app_event_rx, _op_rx) = make_test_app_with_channels().await;
    let thread_id = ThreadId::new();
    let session = test_thread_session(thread_id, test_path_buf("/tmp/project"));
    app.configure_test_session(session.clone());
    app.chat_widget.handle_server_notification(
        turn_started_notification(thread_id, "turn-1"),
        /*replay_kind*/ None,
    );
    app.chat_widget.handle_server_notification(
        agent_message_delta_notification(thread_id, "turn-1", "agent-1", "streaming"),
        /*replay_kind*/ None,
    );
    app.chat_widget
        .apply_external_edit("queued follow-up".to_string());
    app.chat_widget
        .handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    let input_state = app
        .chat_widget
        .capture_thread_input_state()
        .expect("expected queued follow-up state");

    let (chat_widget, _app_event_tx, _rx, mut new_op_rx) =
        make_chatwidget_manual_with_sender().await;
    app.chat_widget = chat_widget;
    app.configure_test_session(session.clone());
    while new_op_rx.try_recv().is_ok() {}

    app.replay_thread_snapshot(
        ThreadEventSnapshot {
            output_tps: None,
            inferred_session: false,
            delegated_turns: Vec::new(),
            session: None,
            turns: Vec::new(),
            events: vec![ThreadBufferedEvent::Notification(Box::new(
                turn_completed_notification(thread_id, "turn-1", TurnStatus::Interrupted),
            ))],
            active_reasoning_item: None,
            reasoning_state: Default::default(),
            latest_turn_id: None,
            input_state: Some(input_state),
        },
        /*resume_restored_queue*/ true,
    );

    assert_eq!(
        app.chat_widget.composer_text_with_pending(),
        "queued follow-up"
    );
    assert!(app.chat_widget.queued_user_message_texts().is_empty());
    assert!(
        new_op_rx.try_recv().is_err(),
        "replayed interrupted turns should restore queued input for editing, not submit it"
    );
}

#[tokio::test]
async fn token_usage_update_refreshes_status_line_with_runtime_context_window() {
    use crate::bottom_pane::StatusLineItem;

    let mut app = make_test_app().await;
    app.chat_widget.setup_status_line(
        vec![
            StatusLineItem::ContextWindowSize,
            StatusLineItem::UsedTokens,
        ],
        /*use_theme_colors*/ true,
    );
    assert_eq!(
        app.chat_widget.config_panel_tui.status_line,
        app.chat_widget.local_settings.tui.status_line
    );
    assert!(app.chat_widget.config_panel_tui.status_line_use_colors);
    assert_eq!(app.chat_widget.status_line_text(), None);

    let thread_id = ThreadId::new();
    for (extensions, window, expected) in [
        (false, 950_000, "950K·8 used"),
        (true, 800_000, "800K·8 used"),
        (false, 900_000, "900K·8 used"),
    ] {
        let before = render_bottom_popup(&app.chat_widget, /*width*/ 60);
        app.chat_widget.statusline_feature_enabled = extensions;
        app.refresh_status_line();
        assert_eq!(render_bottom_popup(&app.chat_widget, /*width*/ 60), before);
        app.handle_thread_event_now(ThreadBufferedEvent::Notification(Box::new(
            token_usage_notification(thread_id, "turn-1", Some(window)),
        )));
        assert!(
            app.chat_widget
                .status_line_content()
                .is_some_and(|status| status.as_native().is_some())
        );
        let rendered = render_bottom_popup(&app.chat_widget, /*width*/ 60);
        assert!(
            rendered.lines().any(|row| row.trim() == expected),
            "{rendered}"
        );
    }
}

#[tokio::test]
async fn collab_receiver_notification_does_not_cache_not_found_thread() {
    let mut app = make_test_app().await;
    let receiver_thread_id =
        ThreadId::from_string("00000000-0000-0000-0000-000000000124").expect("valid thread id");

    app.handle_thread_event_now(ThreadBufferedEvent::Notification(Box::new(
        ServerNotification::ItemCompleted(
            codex_app_server_protocol::ItemCompletedNotification::new(
                ThreadId::new().to_string(),
                "turn-1".to_string(),
                ThreadItemPayload::CollabAgentToolCall {
                    id: "send-1".to_string(),
                    tool: codex_app_server_protocol::CollabAgentTool::SendInput,
                    status: codex_app_server_protocol::CollabAgentToolCallStatus::Failed,
                    sender_thread_id: ThreadId::new().to_string(),
                    receiver_thread_ids: vec![receiver_thread_id.to_string()],
                    prompt: Some("hello".to_string()),
                    model: None,
                    reasoning_effort: None,
                    agents_states: HashMap::from([(
                        receiver_thread_id.to_string(),
                        codex_app_server_protocol::CollabAgentState {
                            status: codex_app_server_protocol::CollabAgentStatus::NotFound,
                            message: None,
                        },
                    )]),
                },
                /*started_at_ms*/ None,
                /*completed_at_ms*/ 0,
            ),
        ),
    )));

    assert_eq!(app.threads.agent_navigation.get(&receiver_thread_id), None);
}

#[tokio::test]
async fn archived_untracked_threads_do_not_appear_in_agent_picker() -> Result<()> {
    let mut app = Box::pin(make_test_app()).await;
    let mut app_server = Box::pin(crate::start_embedded_app_server_for_picker(
        app.chat_widget.config_ref(),
    ))
    .await?;
    let primary_thread_id =
        ThreadId::from_string("00000000-0000-0000-0000-000000000123").expect("valid thread id");
    app.enqueue_primary_thread_session(
        test_thread_session(primary_thread_id, test_path_buf("/tmp/project")),
        Vec::new(),
    )
    .await?;

    let archived_thread_id = ThreadId::new();
    app.handle_app_server_event(
        &app_server,
        codex_app_server_client::AppServerEvent::ServerNotification(Box::new(
            ServerNotification::ThreadArchived(ThreadArchivedNotification {
                thread_id: archived_thread_id.to_string(),
            }),
        )),
    )
    .await;

    assert!(
        !app.threads
            .thread_event_channels
            .contains_key(&archived_thread_id)
    );

    let attachment_thread_id = ThreadId::new();
    app.handle_app_server_event(
        &app_server,
        codex_app_server_client::AppServerEvent::ServerNotification(Box::new(
            ServerNotification::ThreadAttachmentUpdated(ThreadAttachmentUpdatedNotification {
                thread_id: attachment_thread_id.to_string(),
                attachment_type: "pull_request".to_string(),
                identity_key: r#"["github.com","openai","codex",123]"#.to_string(),
                attachment_id: "attachment-1".to_string(),
                operation: ThreadAttachmentOperation::Deleted,
            }),
        )),
    )
    .await;

    assert!(
        !app.threads
            .thread_event_channels
            .contains_key(&attachment_thread_id)
    );

    app.upsert_agent_picker_thread(
        archived_thread_id,
        Some("Missed archive".to_string()),
        Some("worker".to_string()),
        /*is_closed*/ false,
    );
    app.threads
        .thread_event_channels
        .insert(archived_thread_id, ThreadEventChannel::new(/*capacity*/ 1));
    let unloaded = ThreadId::new();
    let metadata = crate::multi_agents::AgentMetadata {
        agent_nickname: Some("Kepler".into()),
        agent_role: Some("observer".into()),
    };
    let request_id = app
        .threads
        .agent_navigation
        .begin_picker_refresh(primary_thread_id)
        .expect("picker refresh after missed archive");
    assert!(
        app.apply_agent_picker_thread_refresh(
            &app_server,
            primary_thread_id,
            request_id,
            Ok(crate::app_event::AgentPickerThreadRefresh {
                threads: Vec::new(),
                archived_threads: HashMap::from([
                    (archived_thread_id, Default::default()),
                    (unloaded, metadata.clone()),
                ]),
            }),
        )
        .is_none()
    );
    assert_eq!(app.chat_widget.collab_agent_metadata(unloaded), metadata);
    assert_eq!(
        app.threads.thread_event_channels[&archived_thread_id].attachment(),
        ThreadEventAttachment::ReplayOnly
    );
    Box::pin(app.open_agent_picker(&mut app_server)).await;
    let archived_picker = render_bottom_popup(&app.chat_widget, /*width*/ 80);
    app.handle_app_server_event(
        &app_server,
        codex_app_server_client::AppServerEvent::ServerNotification(Box::new(
            ServerNotification::ThreadUnarchived(ThreadUnarchivedNotification {
                thread_id: archived_thread_id.to_string(),
            }),
        )),
    )
    .await;

    assert_app_snapshot!(
        "untracked_thread_notifications_agent_picker",
        format!(
            "Archived:\n{archived_picker}\nUnarchived:\n{}",
            render_bottom_popup(&app.chat_widget, /*width*/ 80)
        )
        .replace(&archived_thread_id.to_string(), "[archived]")
    );
    assert_eq!(
        app.threads.agent_navigation.ordered_thread_ids(),
        vec![primary_thread_id, archived_thread_id]
    );
    assert_eq!(app.active_thread_id(), Some(primary_thread_id));
    Ok(())
}

#[tokio::test]
async fn open_agent_picker_keeps_missing_threads_for_replay() -> Result<()> {
    let mut app = Box::pin(make_test_app()).await;
    let mut app_server = Box::pin(crate::start_embedded_app_server_for_picker(
        app.chat_widget.config_ref(),
    ))
    .await
    .expect("embedded app server");
    let thread_id = ThreadId::new();
    app.threads
        .thread_event_channels
        .insert(thread_id, ThreadEventChannel::new(/*capacity*/ 1));

    Box::pin(app.open_agent_picker(&mut app_server)).await;

    assert_eq!(
        app.threads.thread_event_channels.contains_key(&thread_id),
        true
    );
    assert_eq!(
        app.threads.agent_navigation.get(&thread_id),
        Some(&AgentPickerThreadEntry {
            agent_nickname: None,
            agent_role: None,
            agent_path: None,
            is_running: false,
            is_closed: true,
        })
    );
    assert_eq!(
        app.threads.agent_navigation.ordered_thread_ids(),
        vec![thread_id]
    );
    Ok(())
}

#[tokio::test]
async fn open_agent_picker_preserves_cached_metadata_for_replay_threads() -> Result<()> {
    let mut app = Box::pin(make_test_app()).await;
    let mut app_server = Box::pin(crate::start_embedded_app_server_for_picker(
        app.chat_widget.config_ref(),
    ))
    .await
    .expect("embedded app server");
    let thread_id = ThreadId::new();
    app.threads
        .thread_event_channels
        .insert(thread_id, ThreadEventChannel::new(/*capacity*/ 1));
    app.threads.agent_navigation.upsert(
        thread_id,
        Some("Robie".to_string()),
        Some("observer".to_string()),
        /*is_closed*/ true,
    );

    Box::pin(app.open_agent_picker(&mut app_server)).await;

    assert_eq!(
        app.threads.thread_event_channels.contains_key(&thread_id),
        true
    );
    assert_eq!(
        app.threads.agent_navigation.get(&thread_id),
        Some(&AgentPickerThreadEntry {
            agent_nickname: Some("Robie".to_string()),
            agent_role: Some("observer".to_string()),
            agent_path: None,
            is_running: false,
            is_closed: true,
        })
    );
    Ok(())
}

#[tokio::test]
async fn open_agent_picker_preserves_running_hints_until_observed_completion() -> Result<()> {
    let (mut app, mut app_event_rx, _op_rx) = make_test_app_with_channels().await;
    let mut app_server = Box::pin(crate::start_embedded_app_server_for_picker(
        app.chat_widget.config_ref(),
    ))
    .await
    .expect("embedded app server");
    let thread_id = ThreadId::new();
    app.threads
        .thread_event_channels
        .insert(thread_id, ThreadEventChannel::new(/*capacity*/ 4));
    app.threads
        .agent_navigation
        .record_sub_agent_activity(SubAgentActivityDisplay {
            thread_id,
            agent_path: "/root/child".to_string(),
            is_running_hint: true,
        });

    Box::pin(app.open_agent_picker(&mut app_server)).await;

    let mut expected_entry = AgentPickerThreadEntry {
        agent_nickname: None,
        agent_role: None,
        agent_path: Some("/root/child".to_string()),
        is_running: true,
        is_closed: false,
    };
    assert_eq!(
        app.threads.agent_navigation.get(&thread_id),
        Some(&expected_entry)
    );
    let status = loop {
        let event = app_event_rx.try_recv().expect("agent status history cell");
        if let AppEvent::InsertHistoryCell(cell) = event {
            let rendered = lines_to_single_string(&cell.display_lines(/*width*/ 80));
            if rendered.contains("/subagents") {
                break rendered;
            }
        }
    };
    assert_snapshot!(status, @r###"
    /subagents
    Sub-agents running

      • `/root/child`
        No recent activity yet.
    "###);

    app.enqueue_thread_notification(
        thread_id,
        turn_completed_notification(thread_id, "turn-older", TurnStatus::Completed),
    )
    .await?;

    Box::pin(app.open_agent_picker(&mut app_server)).await;

    assert_eq!(
        app.threads.agent_navigation.get(&thread_id),
        Some(&expected_entry)
    );
    app.enqueue_thread_notification(thread_id, turn_started_notification(thread_id, "turn-1"))
        .await?;
    app.enqueue_thread_notification(
        thread_id,
        turn_completed_notification(thread_id, "turn-1", TurnStatus::Completed),
    )
    .await?;

    Box::pin(app.open_agent_picker(&mut app_server)).await;

    expected_entry.is_running = false;
    assert_eq!(
        app.threads.agent_navigation.get(&thread_id),
        Some(&expected_entry)
    );
    app.threads
        .agent_navigation
        .record_sub_agent_activity(SubAgentActivityDisplay {
            thread_id,
            agent_path: "/root/child".to_string(),
            is_running_hint: true,
        });

    Box::pin(app.open_agent_picker(&mut app_server)).await;

    expected_entry.is_running = false;
    assert_eq!(
        app.threads.agent_navigation.get(&thread_id),
        Some(&expected_entry)
    );
    app.enqueue_thread_notification(thread_id, turn_started_notification(thread_id, "turn-2"))
        .await?;

    Box::pin(app.open_agent_picker(&mut app_server)).await;

    expected_entry.is_running = true;
    assert_eq!(
        app.threads.agent_navigation.get(&thread_id),
        Some(&expected_entry)
    );
    Ok(())
}

#[tokio::test]
async fn open_agent_picker_clears_running_hint_from_completed_snapshot() -> Result<()> {
    let mut app = Box::pin(make_test_app()).await;
    let mut app_server = Box::pin(crate::start_embedded_app_server_for_picker(
        app.chat_widget.config_ref(),
    ))
    .await
    .expect("embedded app server");
    let thread_id = ThreadId::new();
    app.threads.thread_event_channels.insert(
        thread_id,
        ThreadEventChannel::new_with_session(
            THREAD_EVENT_CHANNEL_CAPACITY,
            test_thread_session(thread_id, test_path_buf("/tmp/project")),
            vec![test_turn("turn-1", TurnStatus::Completed, Vec::new())],
        ),
    );
    app.threads
        .agent_navigation
        .record_sub_agent_activity(SubAgentActivityDisplay {
            thread_id,
            agent_path: "/root/child".to_string(),
            is_running_hint: true,
        });
    assert!(!app.threads.agent_navigation.is_parent_owned(thread_id));

    Box::pin(app.open_agent_picker(&mut app_server)).await;

    assert_eq!(
        app.threads.agent_navigation.get(&thread_id),
        Some(&AgentPickerThreadEntry {
            agent_nickname: None,
            agent_role: None,
            agent_path: Some("/root/child".to_string()),
            is_running: false,
            is_closed: false,
        })
    );
    Ok(())
}

#[tokio::test]
async fn open_agent_picker_refreshes_replay_only_path_backed_liveness() -> Result<()> {
    let mut app = Box::pin(make_test_app()).await;
    let mut app_server = Box::pin(crate::start_embedded_app_server_for_picker(
        app.chat_widget.config_ref(),
    ))
    .await
    .expect("embedded app server");
    let thread_id = ThreadId::new();
    let mut channel = ThreadEventChannel::new(/*capacity*/ 4);
    channel.mark_replay_only();
    {
        let mut store = channel.store.lock().await;
        store.push_notification(turn_started_notification(thread_id, "turn-1"));
    }
    app.threads.thread_event_channels.insert(thread_id, channel);
    app.threads
        .agent_navigation
        .record_sub_agent_activity(SubAgentActivityDisplay {
            thread_id,
            agent_path: "/root/child".to_string(),
            is_running_hint: true,
        });

    Box::pin(app.open_agent_picker(&mut app_server)).await;

    assert_eq!(
        app.threads.agent_navigation.get(&thread_id),
        Some(&AgentPickerThreadEntry {
            agent_nickname: None,
            agent_role: None,
            agent_path: Some("/root/child".to_string()),
            is_running: false,
            is_closed: true,
        })
    );
    Ok(())
}

#[tokio::test]
async fn open_agent_picker_prunes_terminal_metadata_only_threads() -> Result<()> {
    let mut app = Box::pin(make_test_app()).await;
    let mut app_server = Box::pin(crate::start_embedded_app_server_for_picker(
        app.chat_widget.config_ref(),
    ))
    .await
    .expect("embedded app server");
    let thread_id = ThreadId::new();
    app.threads.agent_navigation.upsert(
        thread_id,
        Some("Ghost".to_string()),
        Some("worker".to_string()),
        /*is_closed*/ false,
    );

    Box::pin(app.open_agent_picker(&mut app_server)).await;

    assert_eq!(app.threads.agent_navigation.get(&thread_id), None);
    assert!(app.threads.agent_navigation.is_empty());
    Ok(())
}

#[tokio::test]
async fn open_agent_picker_marks_terminal_read_errors_closed() -> Result<()> {
    let mut app = Box::pin(make_test_app()).await;
    let mut app_server = Box::pin(crate::start_embedded_app_server_for_picker(
        app.chat_widget.config_ref(),
    ))
    .await
    .expect("embedded app server");
    let thread_id = ThreadId::new();
    app.threads
        .thread_event_channels
        .insert(thread_id, ThreadEventChannel::new(/*capacity*/ 1));
    app.threads.agent_navigation.upsert(
        thread_id,
        Some("Robie".to_string()),
        Some("observer".to_string()),
        /*is_closed*/ false,
    );

    Box::pin(app.open_agent_picker(&mut app_server)).await;

    assert_eq!(
        app.threads.agent_navigation.get(&thread_id),
        Some(&AgentPickerThreadEntry {
            agent_nickname: Some("Robie".to_string()),
            agent_role: Some("observer".to_string()),
            agent_path: None,
            is_running: false,
            is_closed: true,
        })
    );
    Ok(())
}

#[test]
fn open_agent_picker_marks_loaded_threads_open() -> Result<()> {
    const WORKER_THREADS: usize = 1;
    const TEST_STACK_SIZE_BYTES: usize = 8 * 1024 * 1024;

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(WORKER_THREADS)
        .thread_stack_size(TEST_STACK_SIZE_BYTES)
        .enable_all()
        .build()?;

    runtime.block_on(async {
        let mut app = Box::pin(make_test_app()).await;
        let mut app_server = Box::pin(crate::start_embedded_app_server_for_picker(
            app.chat_widget.config_ref(),
        ))
        .await
        .expect("embedded app server");
        let started = app_server
            .start_thread(app.chat_widget.config_ref())
            .await?;
        let thread_id = started.session.thread_id;
        app.threads
            .thread_event_channels
            .insert(thread_id, ThreadEventChannel::new(/*capacity*/ 1));

        Box::pin(app.open_agent_picker(&mut app_server)).await;

        assert_eq!(
            app.threads.agent_navigation.get(&thread_id),
            Some(&AgentPickerThreadEntry {
                agent_nickname: None,
                agent_role: None,
                agent_path: None,
                is_running: false,
                is_closed: false,
            })
        );
        Ok(())
    })
}

#[test]
fn selected_and_resumed_threads_use_server_capability_for_v1_and_v2_children() -> Result<()> {
    const WORKER_THREADS: usize = 1;
    const TEST_STACK_SIZE_BYTES: usize = 12 * 1024 * 1024;

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(WORKER_THREADS)
        .thread_stack_size(TEST_STACK_SIZE_BYTES)
        .enable_all()
        .build()?;

    // Keep the scenario and its large setup/resume futures off the test thread's stack.
    runtime.block_on(Box::pin(async {
        let (mut app, mut app_event_rx, _op_rx) = Box::pin(make_test_app_with_channels()).await;
        let root_thread_id = ThreadId::new();
        let rollout_dir = app
            .config
            .codex_home
            .join("sessions")
            .join("2026")
            .join("01")
            .join("01");
        std::fs::create_dir_all(&rollout_dir)?;
        let root_session_meta = SessionMeta {
            session_id: root_thread_id.into(),
            id: root_thread_id,
            timestamp: "2026-01-01T00:00:00Z".to_string(),
            cwd: app.config.cwd.to_path_buf(),
            originator: "codex-tui-test".to_string(),
            cli_version: "0.0.0".to_string(),
            source: RolloutSessionSource::Cli,
            model_provider: Some(app.config.model_provider_id.clone()),
            multi_agent_version: Some(MultiAgentVersion::V2),
            ..SessionMeta::default()
        };
        let root_session_meta_line = serde_json::json!({
            "timestamp": "2026-01-01T00:00:00Z",
            "type": "session_meta",
            "payload": serde_json::to_value(root_session_meta)?,
        });
        std::fs::write(
            rollout_dir.join(format!(
                "rollout-2026-01-01T00-00-00-{root_thread_id}.jsonl"
            )),
            format!("{root_session_meta_line}\n"),
        )?;
        let mut child_thread_ids = Vec::new();
        for (index, multi_agent_version) in [MultiAgentVersion::V1, MultiAgentVersion::V2]
            .into_iter()
            .enumerate()
        {
            let child_thread_id = ThreadId::new();
            let timestamp = format!("2026-01-01T00:00:0{index}Z");
            let session_meta = SessionMeta {
                session_id: root_thread_id.into(),
                id: child_thread_id,
                parent_thread_id: Some(root_thread_id),
                timestamp: timestamp.clone(),
                cwd: app.config.cwd.to_path_buf(),
                originator: "codex-tui-test".to_string(),
                cli_version: "0.0.0".to_string(),
                source: RolloutSessionSource::SubAgent(SubAgentSource::ThreadSpawn {
                    parent_thread_id: root_thread_id,
                    depth: 1,
                    agent_path: None,
                    agent_nickname: Some(format!("child-{index}")),
                    agent_role: Some("worker".to_string()),
                }),
                model_provider: Some(app.config.model_provider_id.clone()),
                multi_agent_version: Some(multi_agent_version),
                ..SessionMeta::default()
            };
            let rollout_path = rollout_dir.join(format!(
                "rollout-2026-01-01T00-00-0{index}-{child_thread_id}.jsonl"
            ));
            let session_meta_line = serde_json::json!({
                "timestamp": timestamp,
                "type": "session_meta",
                "payload": serde_json::to_value(session_meta)?,
            });
            let saved_message = format!("Saved work from child-{index}");
            let response_item = serde_json::json!({
                "timestamp": timestamp,
                "type": "response_item",
                "payload": {
                    "type": "message", "role": "user",
                    "content": [{"type": "input_text", "text": saved_message}]
                }
            });
            let user_message = serde_json::json!({
                "timestamp": timestamp,
                "type": "event_msg",
                "payload": {"type": "user_message", "message": saved_message, "kind": "plain"}
            });
            std::fs::write(
                rollout_path,
                format!("{session_meta_line}\n{response_item}\n{user_message}\n"),
            )?;
            child_thread_ids.push(child_thread_id);
        }

        // Cold-resume the persisted V2 root so its children are registered before selection.
        std::fs::write(
            app.config.codex_home.join("config.toml"),
            "thread_unload_delay_secs = 0\n",
        )?;
        let mut app_server = Box::pin(crate::start_embedded_app_server_for_picker(
            &app.config,
        ))
        .await?;
        let root = Box::pin(app_server.resume_thread(
            &app.local_settings,
            app.config.clone(),
            root_thread_id,
            crate::app_server_session::ResumeModelSettings::PreserveExistingThread,
        ))
        .await?;
        app.enqueue_primary_thread_session(root.session, root.turns)
            .await?;
        app.submit_active_thread_op(&mut app_server, Op::set_thread_name("Review changes".into()))
            .await?;
        let mut tui = crate::tui::test_support::make_test_tui()?;
        // Resume hints use the saved name. Process its receipt before draining unrelated events.
        let saved = super::agents_overview::tests::next_rename_result(&mut app_event_rx).await;
        app.handle_event(&mut tui, &mut app_server, saved).await?;
        for (index, (child_thread_id, multi_agent_version)) in child_thread_ids
            .iter()
            .copied()
            .zip([MultiAgentVersion::V1, MultiAgentVersion::V2])
            .enumerate()
        {
            while app_event_rx.try_recv().is_ok() {}
            assert_eq!(
                app_server.thread_read(child_thread_id, /*include_turns*/ false).await?.status,
                codex_app_server_protocol::ThreadStatus::NotLoaded
            );
            app.select_agent_thread(&mut tui, &mut app_server, child_thread_id)
                .await?;
            assert_eq!(app.active_thread_id(), Some(child_thread_id));
            assert_eq!(
                app.threads.agent_navigation.is_parent_owned(child_thread_id),
                multi_agent_version == MultiAgentVersion::V2
            );
            let composer = normalize_snapshot_paths(render_bottom_popup(&app.chat_widget, /*width*/ 80));
            let exit = app
                .exit_info(ExitReason::UserRequested).await
                .format_exit_messages(/*color_enabled*/ false)
                .join("\n")
                .replace(&root_thread_id.to_string(), "ROOT_ID")
                .replace(&child_thread_id.to_string(), "CHILD_ID");
            assert_app_snapshot!(
                format!("selected_unloaded_subagent_{multi_agent_version:?}"),
                format!("{composer}\n\n{exit}")
            );
            let saved_message = format!("Saved work from child-{index}");
            while let Ok(event) = app_event_rx.try_recv() {
                if let AppEvent::InsertHistoryCell(cell) = event {
                    app.transcript_cells.push(Arc::from(cell));
                }
            }
            assert!(
                app.render_transcript_lines_for_reflow(/*width*/ 80)
                    .lines
                    .iter()
                    .any(|line| rendered_line_text(line).contains(&saved_message))
            );
            app.select_agent_thread(&mut tui, &mut app_server, root_thread_id)
                .await?;
            app_server.thread_unsubscribe(child_thread_id).await?;
            let closed = tokio::time::timeout(Duration::from_secs(/*secs*/ 5), async {
                while let Some(event) = app_server.next_event().await {
                    if matches!(&event.event,
                        codex_app_server_client::AppServerEvent::ServerNotification(notification)
                            if matches!(notification.as_ref(), ServerNotification::ThreadClosed(closed)
                                if closed.thread_id == child_thread_id.to_string()))
                    {
                        return event;
                    }
                }
                panic!("server event stream ended before the child closed");
            })
            .await?;
            while app_event_rx.try_recv().is_ok() {}
            app.select_agent_thread(&mut tui, &mut app_server, child_thread_id)
                .await?;
            // A queued close from the old runtime must not undo the new attachment.
            app.handle_backend_event(&app_server, closed).await;
            app.drain_active_thread_events(&mut tui).await?;
            assert_eq!(app.active_thread_id(), Some(child_thread_id));
            assert!(!matches!(
                app_server.thread_read(child_thread_id, /*include_turns*/ false).await?.status,
                codex_app_server_protocol::ThreadStatus::NotLoaded
            ));
            while let Ok(event) = app_event_rx.try_recv() {
                if let AppEvent::InsertHistoryCell(cell) = event {
                    app.transcript_cells.push(Arc::from(cell));
                }
            }
            assert!(
                app.render_transcript_lines_for_reflow(/*width*/ 80)
                    .lines
                    .iter()
                    .any(|line| rendered_line_text(line).contains(&saved_message))
            );
        }
        app.select_agent_thread(&mut tui, &mut app_server, root_thread_id)
            .await?;

        app.threads.agent_navigation
            .record_sub_agent_activity(SubAgentActivityDisplay {
                thread_id: child_thread_ids[0],
                agent_path: "/root/child-0".to_string(),
                is_running_hint: true,
            });
        app.threads.thread_event_channels.remove(&child_thread_ids[1]);
        let backfill = app.backfill_loaded_subagent_threads(&mut app_server).await;
        assert!(backfill.completed);
        assert_eq!(
            backfill.refreshed_thread_ids,
            [child_thread_ids[1]].into_iter().collect()
        );
        assert_eq!(
            app.threads.agent_navigation.get(&child_thread_ids[0]),
            Some(&AgentPickerThreadEntry {
                agent_nickname: Some("child-0".to_string()),
                agent_role: Some("worker".to_string()),
                agent_path: Some("/root/child-0".to_string()),
                is_running: true,
                is_closed: false,
            })
        );
        assert!(!app.threads.agent_navigation.is_parent_owned(child_thread_ids[0]));
        assert!(app.threads.agent_navigation.is_parent_owned(child_thread_ids[1]));

        app.select_agent_thread(&mut tui, &mut app_server, child_thread_ids[0])
            .await?;
        while app_event_rx.try_recv().is_ok() {}
        app.chat_widget
            .restore_user_message_to_composer("v1 remains writable".into());
        app.chat_widget
            .handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(
            std::iter::from_fn(|| app_event_rx.try_recv().ok())
                .any(|event| matches!(event, AppEvent::CodexOp(Op::UserTurn { .. })))
        );

        app.select_agent_thread(&mut tui, &mut app_server, child_thread_ids[1])
            .await?;
        while app_event_rx.try_recv().is_ok() {}
        app.chat_widget
            .restore_user_message_to_composer("v2 stays view-only".into());
        let draft = app.chat_widget.composer_text_with_pending();
        app.chat_widget
            .handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));

        assert_eq!(app.chat_widget.composer_text_with_pending(), draft);
        assert!(
            !std::iter::from_fn(|| app_event_rx.try_recv().ok())
                .any(|event| matches!(event, AppEvent::CodexOp(Op::UserTurn { .. })))
        );

        let resumed = Box::pin(app_server.resume_thread(
            &app.local_settings,
            app.config.clone(),
            child_thread_ids[1],
            app.resume_model_settings(&app.config),
        ))
        .await?;
        assert!(resumed.blocks_direct_input);
        app.replace_chat_widget_with_app_server_thread(
            &mut tui,
            &mut app_server,
            resumed,
            crate::app::session_lifecycle::ThreadAttachPresentation::SessionLineage,
            /*initial_user_message*/ None,
        )
        .await?;
        while app_event_rx.try_recv().is_ok() {}
        assert_eq!(app.exit_info(ExitReason::UserRequested).await.resume_hint, None);
        app.chat_widget
            .restore_user_message_to_composer("direct resume stays view-only".into());
        let draft = app.chat_widget.composer_text_with_pending();
        app.chat_widget
            .handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));

        assert_eq!(app.chat_widget.composer_text_with_pending(), draft);
        assert!(
            !std::iter::from_fn(|| app_event_rx.try_recv().ok())
                .any(|event| matches!(event, AppEvent::CodexOp(Op::UserTurn { .. })))
        );
        Ok(())
    }))
}

#[test]
fn attach_live_thread_for_selection_rejects_empty_non_ephemeral_fallback_threads() -> Result<()> {
    const WORKER_THREADS: usize = 1;
    const TEST_STACK_SIZE_BYTES: usize = 8 * 1024 * 1024;

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(WORKER_THREADS)
        .thread_stack_size(TEST_STACK_SIZE_BYTES)
        .enable_all()
        .build()?;

    runtime.block_on(async {
        let config_owner = make_test_app().await;
        let config = config_owner.chat_widget.config_ref().clone();
        let mut app_server = crate::start_embedded_app_server_for_picker(&config)
            .await
            .expect("embedded app server");
        let started = app_server.start_thread(&config).await?;
        let thread_id = started.session.thread_id;
        let mut app = make_test_app().await;
        app.threads.agent_navigation.upsert(
            thread_id,
            Some("Scout".to_string()),
            Some("worker".to_string()),
            /*is_closed*/ false,
        );

        let err = app
            .attach_live_thread_for_selection(&mut app_server, thread_id)
            .await
            .expect_err("empty fallback should not attach as a blank replay-only thread");

        assert_eq!(
            err.to_string(),
            format!("Agent thread {thread_id} is not yet available for replay or live attach.")
        );
        assert!(!app.threads.thread_event_channels.contains_key(&thread_id));
        Ok(())
    })
}

#[test]
fn attach_live_thread_for_selection_rejects_unmaterialized_fallback_threads() -> Result<()> {
    const WORKER_THREADS: usize = 1;
    const TEST_STACK_SIZE_BYTES: usize = 8 * 1024 * 1024;

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(WORKER_THREADS)
        .thread_stack_size(TEST_STACK_SIZE_BYTES)
        .enable_all()
        .build()?;

    runtime.block_on(async {
        let mut app = make_test_app().await;
        let mut app_server =
            crate::start_embedded_app_server_for_picker(app.chat_widget.config_ref()).await?;
        let mut ephemeral_config = app.chat_widget.config_ref().clone();
        ephemeral_config.ephemeral = true;
        let started = app_server.start_thread(&ephemeral_config).await?;
        let thread_id = started.session.thread_id;
        app.threads.agent_navigation.upsert(
            thread_id,
            Some("Scout".to_string()),
            Some("worker".to_string()),
            /*is_closed*/ false,
        );

        let err = app
            .attach_live_thread_for_selection(&mut app_server, thread_id)
            .await
            .expect_err("ephemeral fallback should not attach as a blank live thread");

        assert_eq!(
            err.to_string(),
            format!("Agent thread {thread_id} is not yet available for replay or live attach.")
        );
        assert!(!app.threads.thread_event_channels.contains_key(&thread_id));
        Ok(())
    })
}

enum DuringOpen {
    Navigate,
    Close,
    Question,
    Fork,
}

async fn reopen_saved_side_chat(during: DuringOpen) -> Result<()> {
    use crate::app_server_session::ResumeModelSettings;
    use crate::app_server_session::SideChatStorage;
    use codex_app_server_client::AppServerEvent;
    use std::io::Write;

    let (mut app, mut events, _ops) = make_test_app_with_channels().await;
    let model = core_test_support::responses::start_mock_server().await;
    app_test_support::MockResponsesConfig::new(&model.uri())
        .with_root_config("thread_unload_delay_secs = 0")
        .write(&app.config.codex_home)?;
    app.config = app
        .rebuild_config_for_cwd(app.config.cwd.to_path_buf())
        .await?;
    let config = app.config.clone();
    let mut server = Box::pin(crate::start_embedded_app_server_for_picker(&config)).await?;
    let parent = server.start_thread(&config).await?.session.thread_id;
    side_chat_policy_tests::ask(&mut server, &model, parent, "Parent-only prompt").await?;
    server.thread_set_name(parent, "New name".into()).await?;
    let incomplete = boxed_future!(server.fork_side_thread(
        &app.local_settings,
        config.clone(),
        /*parent_permissions*/ None,
        parent,
        /*selected_profile*/ None,
        SideChatStorage::Attached,
    ))
    .await?
    .session
    .thread_id;
    let fork = boxed_future!(server.sidebar_fork(
        app.local_settings.clone(),
        config.clone(),
        /*parent_permissions*/ None,
        parent,
        /*profile*/ None,
        SideChatStorage::Attached,
    ))
    .await?;
    assert_eq!(fork.boundary, Ok(()));
    let child = boxed_future!(server.fork_side_thread(
        &app.local_settings,
        config.clone(),
        /*parent_permissions*/ None,
        parent,
        /*selected_profile*/ None,
        SideChatStorage::Attached,
    ))
    .await?
    .session
    .thread_id;
    // Older daemons copy the parent's name before the client can write the side-chat boundary.
    server.thread_set_name(child, "New name".into()).await?;
    server
        .thread_inject_items(
            child,
            codex_context_fragments::SideConversationPolicy::Attached.fork_items(),
        )
        .await?;
    let children = [fork.thread.session.thread_id, child];
    server.shutdown().await?;

    // The legacy name predates the boundary. Give it a fixed timestamp because the
    // index has finer precision than the rollout and both writes can share a millisecond.
    writeln!(
        std::fs::OpenOptions::new()
            .append(true)
            .open(config.codex_home.join("session_index.jsonl"))?,
        "{}",
        serde_json::json!({"id": child, "thread_name": "New name", "updated_at": "2020-01-01T00:00:00Z"})
    )?;

    let child_id = child.to_string();
    // A cold resume before the first prompt can seed the summary from the parent's history.
    let mut server = Box::pin(crate::start_embedded_app_server_for_picker(&config)).await?;
    let started = server
        .resume_thread(
            &app.local_settings,
            config.clone(),
            child,
            ResumeModelSettings::PreserveExistingThread,
        )
        .await?;
    assert!(
        started.turns.is_empty(),
        "inherited turns should stay hidden"
    );
    side_chat_policy_tests::ask(&mut server, &model, child, "Child-only prompt").await?;
    let expected_child_turn = server
        .thread_read(child, /*include_turns*/ true)
        .await?
        .turns
        .pop()
        .expect("completed child turn");
    server.shutdown().await?;

    // Preparing an already known child keeps its tool availability and visible history.
    let (mut remote, _, proxy) =
        session_lifecycle_requests::start_recording_remote_app_server(&config).await?;
    remote.remember_task_tool_thread(child);
    let mut view = remote.attachment_view(child);
    let reopened = view
        .resume_thread(
            &app.local_settings,
            config.clone(),
            child,
            ResumeModelSettings::PreserveSideConversation,
        )
        .await?;
    assert_eq!(reopened.session.thread_id, child);
    assert_eq!(reopened.turns.len(), 1);
    assert!(reopened.task_tools_available);
    remote.shutdown().await?;
    proxy.await??;

    let mut server = Box::pin(crate::start_embedded_app_server_for_picker(&config)).await?;
    let started = server
        .resume_thread(
            &app.local_settings,
            config,
            parent,
            ResumeModelSettings::PreserveExistingThread,
        )
        .await?;
    app.enqueue_primary_thread_session(started.session, started.turns)
        .await?;
    while events.try_recv().is_ok() {}
    let mut tui = crate::tui::test_support::make_test_tui()?;
    enable_side_retention(&mut app)?;
    app.local_settings.tui.animations = false;
    tui.set_owned_screen(/*owned*/ true)?;

    let open_chooser = [
        KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL),
        KeyCode::Char('t').into(),
    ];
    for key in open_chooser {
        boxed_future!(app.handle_tui_event(&mut tui, &mut server, TuiEvent::Key(key))).await?;
    }
    let size = Size::new(/*width*/ 208, /*height*/ 14);
    let narrow = Size::new(/*width*/ 106, size.height);
    let mut states = Vec::new();
    let mut capture = |label: &str, frame: String| {
        let sidebar = frame
            .lines()
            .skip(1)
            .take(usize::from(size.height - 2))
            .map(|line| line.split_once('│').expect("sidebar divider").1.trim_end())
            .collect::<Vec<_>>()
            .join("\n");
        states.push(format!("{label}\n{}", sidebar.trim_end()));
    };
    let mut finish_discovery =
        async |app: &mut App, tui: &mut tui::Tui, server: &mut AppServerSession| -> Result<()> {
            time::timeout(Duration::from_secs(5), async {
                while app.sidebar().unwrap().discovery.request().is_some() {
                    let event = events.recv().await.expect("discovery response");
                    boxed_future!(app.handle_event(tui, server, event)).await?;
                }
                Ok(())
            })
            .await?
        };
    let enter = KeyEvent::from(KeyCode::Enter);
    let release_enter =
        KeyEvent::new_with_kind(KeyCode::Enter, KeyModifiers::NONE, KeyEventKind::Release);
    capture("Loading", side_frame(&mut app, &mut tui, size)?);
    if matches!(during, DuringOpen::Navigate) {
        // Archiving an unrelated thread while the chooser is loading restarts its list.
        let stale = app.sidebar().unwrap().discovery.request().unwrap();
        app.handle_app_server_event(
            &server,
            AppServerEvent::ServerNotification(Box::new(ServerNotification::ThreadArchived(
                ThreadArchivedNotification {
                    thread_id: ThreadId::new().to_string(),
                },
            ))),
        )
        .await;
        assert!(matches!(
            app.sidebar().unwrap().discovery,
            crate::sidebar_chooser::Discovery::Loading { request, cycle: false, .. } if request != stale
        ));
    }
    finish_discovery(&mut app, &mut tui, &mut server).await?;
    assert_eq!(
        app.sidebar().unwrap().latest_prompts,
        HashMap::from([
            (children[0], String::new()),
            (child, "Child-only prompt".to_string())
        ])
    );
    assert_eq!(app.sidebar().unwrap().choice, 1);
    // The last frame showed New, but the first saved chat is now selected.
    boxed_future!(app.handle_tui_event(&mut tui, &mut server, TuiEvent::Key(enter))).await?;
    assert_eq!(app.current_displayed_thread_id(), Some(parent));
    boxed_future!(app.handle_tui_event(&mut tui, &mut server, TuiEvent::Key(release_enter)))
        .await?;
    app.refresh_saved_chats(&server, parent);
    let request = app.sidebar().unwrap().discovery.request().unwrap();
    let empty = AppEvent::SavedSideChatsLoaded {
        backend_id: server.backend_id(),
        parent,
        request,
        result: Ok(crate::app_event::SavedSideChatData::Choices(Vec::new())),
    };
    boxed_future!(app.handle_event(&mut tui, &mut server, empty)).await?;
    capture("Empty result", side_frame(&mut app, &mut tui, size)?);
    app.refresh_saved_chats(&server, parent);
    let request = app.sidebar().unwrap().discovery.request().unwrap();
    let backend_id = server.backend_id();
    let failure = |request, message: &str| AppEvent::SavedSideChatsLoaded {
        backend_id,
        parent,
        request,
        result: Err(message.into()),
    };
    let failed = failure(request, "Permission denied by storage");
    boxed_future!(app.handle_event(&mut tui, &mut server, failed)).await?;
    capture("Initial failure", side_frame(&mut app, &mut tui, narrow)?);
    boxed_future!(app.handle_tui_event(
        &mut tui,
        &mut server,
        TuiEvent::Key(KeyCode::Enter.into())
    ))
    .await?;
    let retry = app.sidebar().unwrap().discovery.request().unwrap();
    assert_ne!(request, retry);
    capture("Retry in progress", side_frame(&mut app, &mut tui, size)?);
    finish_discovery(&mut app, &mut tui, &mut server).await?;
    side_frame(&mut app, &mut tui, size)?;
    // A held Enter can keep producing Press events after the retry row disappears.
    for key in [
        KeyEvent::new_with_kind(KeyCode::Enter, KeyModifiers::NONE, KeyEventKind::Repeat),
        enter,
    ] {
        boxed_future!(app.handle_tui_event(&mut tui, &mut server, TuiEvent::Key(key))).await?;
    }
    assert_eq!(app.current_displayed_thread_id(), Some(parent));
    boxed_future!(app.handle_tui_event(&mut tui, &mut server, TuiEvent::Key(release_enter)))
        .await?;
    app.sidebar_mut().choice = 0;
    app.hide_sidebar(&mut tui, &mut server).await?;
    app.restore_sidebar(&mut tui, &mut server).await?;
    assert_eq!(app.sidebar().unwrap().choice, 0);
    app.sidebar_mut().choice = 1;
    app.refresh_saved_chats(&server, parent);
    let request = app.sidebar().unwrap().discovery.request().unwrap();
    capture(
        "Refreshing cached chats",
        side_frame(&mut app, &mut tui, size)?,
    );
    let failed = failure(request, "Refresh failed");
    boxed_future!(app.handle_event(&mut tui, &mut server, failed)).await?;
    capture(
        "Cached chats after failure",
        side_frame(&mut app, &mut tui, size)?,
    );
    assert_eq!(app.sidebar().unwrap().choice, 1);

    // Another client writes to the first chat while this chooser stays open.
    let sibling = children[0];
    server
        .resume_thread(
            &app.local_settings,
            app.config.clone(),
            sibling,
            ResumeModelSettings::PreserveExistingThread,
        )
        .await?;
    server
        .thread_set_name(sibling, "Named sibling".into())
        .await?;
    let latest = "Latest request\nwith 界界界 and enough words to overflow a narrow sidebar";
    for prompt in ["Earlier request", latest] {
        side_chat_policy_tests::ask(&mut server, &model, sibling, prompt).await?;
    }
    for key in [KeyCode::Char('k'), KeyCode::Char('j')] {
        boxed_future!(app.handle_tui_event(&mut tui, &mut server, TuiEvent::Key(key.into())))
            .await?;
    }
    assert!(app.sidebar().unwrap().discovery.request().is_none());
    assert!(app.sidebar().unwrap().latest_prompts[&sibling].is_empty());
    // Only the selected sibling fits. + starts the refresh and the chord joins it.
    side_frame(&mut app, &mut tui, Size::new(size.width, /*height*/ 10))?;
    let strip = app.conversation_frame.sidebar_tab_strip().unwrap();
    for kind in [
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
    ] {
        let click = mouse(kind, strip.right() - 6, strip.y);
        boxed_future!(app.handle_tui_event(&mut tui, &mut server, click)).await?;
    }
    let request = app.sidebar().unwrap().discovery.request().unwrap();
    for key in open_chooser {
        boxed_future!(app.handle_tui_event(&mut tui, &mut server, TuiEvent::Key(key))).await?;
    }
    assert_eq!(app.sidebar().unwrap().discovery.request(), Some(request));
    finish_discovery(&mut app, &mut tui, &mut server).await?;
    assert_eq!(
        app.sidebar().unwrap().latest_prompts,
        HashMap::from([(sibling, latest.replace('\n', " "))])
    );
    // One unreadable chat must not discard the other chats' refreshed previews.
    let missing = ThreadId::new();
    assert_eq!(
        server
            .latest_side_chat_prompts(vec![sibling, missing, child])
            .await,
        HashMap::from([
            (sibling, latest.replace('\n', " ")),
            (missing, String::new()),
            (child, "Child-only prompt".to_string()),
        ])
    );
    capture("Refreshed chats", side_frame(&mut app, &mut tui, narrow)?);

    let reply = format!(
        "<send_user_message_question_reply>{}</send_user_message_question_reply>",
        serde_json::json!({"questionItemId": "choice", "question": "Which branch?", "answer": "Keep ## My request for Codex: literal"})
    );
    for (prompt, expected) in [
        (
            "# Context\n## My request for Codex:\nOld context\n## My request for Codex:\nActual request",
            "Actual request",
        ),
        (
            reply.as_str(),
            "> Which branch? Keep ## My request for Codex: literal",
        ),
    ] {
        side_chat_policy_tests::ask(&mut server, &model, sibling, prompt).await?;
        assert_eq!(
            server.latest_side_chat_prompts(vec![sibling]).await,
            HashMap::from([(sibling, expected.to_string())])
        );
    }
    app.refresh_saved_chats(&server, parent);
    finish_discovery(&mut app, &mut tui, &mut server).await?;
    capture("Readable reply", side_frame(&mut app, &mut tui, narrow)?);
    insta::assert_snapshot!("saved_chat_discovery_states", states.join("\n\n"));
    app.threads.pending_server_profiles.insert(
        parent,
        PermissionProfileSelection {
            profile_id: "pending".into(),
            display_label: "pending".into(),
            approval_policy: None,
            approvals_reviewer: None,
        },
    );
    boxed_future!(app.handle_tui_event(
        &mut tui,
        &mut server,
        TuiEvent::Key(KeyCode::Enter.into())
    ))
    .await?;
    drain_app_events(&mut app, &mut tui, &mut server, &mut events).await?;
    let frame = side_frame(&mut app, &mut tui, size)?;
    assert_eq!(
        frame
            .matches("Wait for permissions to update before switching tasks.")
            .count(),
        1
    );
    assert_eq!(app.current_displayed_thread_id(), Some(parent));
    app.threads.pending_server_profiles.remove(&parent);
    app.local_settings.tui.keymap = toml::from_str("[list]\naccept = ['f5 g']")?;
    enable_side_retention(&mut app)?;
    let painted_frame = std::mem::take(&mut app.conversation_frame);
    let pane = app.sidebar_mut();
    let child_choice = pane.chat_tabs().choice_index(child).expect("saved child");
    pane.choice = child_choice - 1;
    pane.chooser_scroll = Default::default();
    pane.focus_document_request = Some(uuid::Uuid::new_v4());
    for key in [KeyCode::Down, KeyCode::F(5), KeyCode::Char('g')] {
        boxed_future!(app.handle_tui_event(&mut tui, &mut server, TuiEvent::Key(key.into())))
            .await?;
    }
    assert_eq!(app.sidebar().expect("sidebar").choice, child_choice);
    assert!(
        app.sidebar()
            .expect("sidebar")
            .focus_document_request
            .is_none()
    );
    app.conversation_frame = painted_frame;
    let opening = side_frame(&mut app, &mut tui, size)?;
    let status = opening
        .lines()
        .filter_map(|row| row.split_once('│').map(|(_, pane)| pane.trim()))
        .find(|row| row.contains("Opening…"));
    insta::assert_snapshot!(status.expect("opening row"), @"› ◌ Child-only prompt  Opening…");
    assert_eq!(app.current_displayed_thread_id(), Some(parent));
    // Hold the completed request at the foreground installation boundary. Moving away,
    // cancelling and reselecting the same child must share that request.
    let completed = loop {
        let event = app
            .saved_openings
            .next_event(&mut events)
            .await
            .expect("child preparation");
        if matches!(&event, AppEvent::SavedChatPrepared { .. }) {
            break event;
        }
        boxed_future!(app.handle_event(&mut tui, &mut server, event)).await?;
    };
    let wait_for_close = async |server: &mut AppServerSession| {
        while let Some(event) = server.next_event().await {
            if matches!(&event.event, AppServerEvent::ServerNotification(n)
                if matches!(n.as_ref(), ServerNotification::ThreadClosed(c) if c.thread_id == child.to_string()))
            {
                return;
            }
        }
        panic!("connection closed before the child");
    };
    if matches!(during, DuringOpen::Question | DuringOpen::Fork) {
        // Pending questions replay before the resumed child's history finishes loading.
        let mut request = request_user_input_request(child, "during-open", "saved-child-question");
        if let ServerRequest::ToolRequestUserInput { params, .. } = &mut request {
            params
                .questions
                .push(codex_app_server_protocol::ToolRequestUserInputQuestion {
                    id: "saved-child".into(),
                    header: "Saved child".into(),
                    question: "Continue the saved child?".into(),
                    is_other: false,
                    is_secret: false,
                    options: None,
                });
        }
        app.handle_app_server_event(&server, AppServerEvent::ServerRequest(Box::new(request)))
            .await;
        app.surface_pending_inactive_thread_interactive_requests()
            .await?;
        assert!(!app.chat_widget.has_active_modal());
    }
    if matches!(during, DuringOpen::Fork) {
        let terminal_size = tui.terminal.size()?;
        side_frame(&mut app, &mut tui, terminal_size)?;
        for key in [
            KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL),
            KeyCode::Char('c').into(),
        ] {
            boxed_future!(app.handle_tui_event(&mut tui, &mut server, TuiEvent::Key(key))).await?;
        }
        boxed_future!(app.handle_event(
            &mut tui,
            &mut server,
            AppEvent::ForkCurrentSession { name: None }
        ))
        .await?;
        assert_ne!(app.current_displayed_thread_id(), Some(parent));
        let mut replacement =
            boxed_future!(crate::start_embedded_app_server_for_picker(&app.config)).await?;
        boxed_future!(app.handle_event(&mut tui, &mut replacement, completed)).await?;
        // A reconnect rotates the UI event receiver while the old connection still has a release to do.
        let (tx, mut new_events) = tokio::sync::mpsc::unbounded_channel();
        app.app_event_tx = AppEventSender::new(tx);
        drop(events);
        let released = app
            .saved_openings
            .next_event(&mut new_events)
            .await
            .expect("original subscription released");
        assert!(
            matches!(released, AppEvent::SavedChatReleased { target, .. } if target.child == child)
        );
        boxed_future!(app.handle_event(&mut tui, &mut replacement, released)).await?;
        replacement.shutdown().await?;
        wait_for_close(&mut server).await;
        server.shutdown().await?;
        return Ok(());
    }
    if matches!(during, DuringOpen::Close | DuringOpen::Question) {
        use codex_app_server_protocol::ThreadReadState;
        use codex_app_server_protocol::ThreadReadStateChangedNotification;
        use codex_app_server_protocol::ThreadUnreadPosition;

        let closed = matches!(during, DuringOpen::Close);
        if closed {
            server.thread_unsubscribe(child).await?;
            wait_for_close(&mut server).await;
        }
        let receipt = ThreadReadState {
            first_unread: Some(ThreadUnreadPosition::ThreadStart),
            revision: "during-open".into(),
        };
        server.remember_read_state(child, Some(receipt.clone()));
        for notification in [
            ServerNotification::ThreadReadStateChanged(ThreadReadStateChangedNotification {
                thread_id: child.to_string(),
                read_state: receipt,
            }),
            thread_closed_notification(child),
        ] {
            app.handle_app_server_event(
                &server,
                AppServerEvent::ServerNotification(Box::new(notification)),
            )
            .await;
        }
        boxed_future!(app.handle_event(&mut tui, &mut server, completed)).await?;
        while app.current_displayed_thread_id() == Some(parent) {
            let event = app
                .saved_openings
                .next_event(&mut events)
                .await
                .expect("verified runtime");
            boxed_future!(app.handle_event(&mut tui, &mut server, event)).await?;
        }
        assert_eq!(app.current_displayed_thread_id(), Some(child));
        assert_eq!(
            (
                app.threads.thread_event_channels[&child].attachment(),
                app.threads.agent_navigation.get(&child).unwrap().is_closed,
                server.viewed_revision(child, /*frozen*/ false)
            ),
            (
                if closed {
                    ThreadEventAttachment::ReplayOnly
                } else {
                    ThreadEventAttachment::Live
                },
                closed,
                Some("during-open".into())
            )
        );
        if !closed {
            assert!(
                render_bottom_popup(&app.chat_widget, /*width*/ 80)
                    .contains("Continue the saved child?")
            );
        }
        server.shutdown().await?;
        return Ok(());
    }
    boxed_future!(app.handle_tui_event(&mut tui, &mut server, TuiEvent::Key(KeyCode::Esc.into())))
        .await?;
    // A legacy terminal reports a held Escape as another press.
    boxed_future!(app.handle_tui_event(&mut tui, &mut server, TuiEvent::Key(KeyCode::Esc.into())))
        .await?;
    assert_eq!(app.chooser_focus(), Some(sidebar::PaneFocus::Sidebar));
    boxed_future!(app.handle_tui_event(
        &mut tui,
        &mut server,
        TuiEvent::Key(KeyEvent::new_with_kind(
            KeyCode::Esc,
            KeyModifiers::NONE,
            KeyEventKind::Release
        ))
    ))
    .await?;
    assert!(app.sidebar().unwrap().opening.is_none());
    assert!(app.sidebar().unwrap().chat_tabs().ids.is_empty());
    for key in [KeyCode::F(5), KeyCode::Char('g')] {
        boxed_future!(app.handle_tui_event(&mut tui, &mut server, TuiEvent::Key(key.into())))
            .await?;
    }
    server
        .thread_settings_update(codex_app_server_protocol::ThreadSettingsUpdateParams {
            thread_id: child.to_string(),
            approval_policy: Some(AskForApproval::OnRequest),
            ..Default::default()
        })
        .await?;
    let settings = next_thread_settings_updated(&mut server, child).await;
    let live_policy = settings.thread_settings.approval_policy;
    app.handle_app_server_event(
        &server,
        AppServerEvent::ServerNotification(Box::new(ServerNotification::ThreadSettingsUpdated(
            settings,
        ))),
    )
    .await;
    // The saved name has settled, but the earlier attachment has yet to install.
    let edit = AppEvent::RenameAgentsOverviewThread {
        thread_id: child,
        name: "Edited while opening".into(),
    };
    app.handle_event(&mut tui, &mut server, edit).await?;
    let saved = super::agents_overview::tests::next_rename_result(&mut events).await;
    app.handle_event(&mut tui, &mut server, saved).await?;
    let notifications = [
        turn_started_notification(child, "during-open"),
        agent_message_delta_notification(child, "during-open", "live-item", "first"),
        agent_message_delta_notification(child, "during-open", "live-item", " second"),
    ];
    for notification in notifications {
        app.handle_app_server_event(
            &server,
            AppServerEvent::ServerNotification(Box::new(notification)),
        )
        .await;
    }
    boxed_future!(app.handle_event(&mut tui, &mut server, completed)).await?;
    assert_eq!(app.current_displayed_thread_id(), Some(child));
    let held_accept = |kind| KeyEvent::new_with_kind(KeyCode::Char('g'), KeyModifiers::NONE, kind);
    assert!(
        app.chat_widget
            .consume_view_transition_key_event(held_accept(KeyEventKind::Repeat))
    );
    assert!(
        app.chat_widget
            .consume_view_transition_key_event(held_accept(KeyEventKind::Release))
    );
    assert!(
        !app.chat_widget
            .consume_view_transition_key_event(held_accept(KeyEventKind::Press))
    );
    {
        let store = app.threads.thread_event_channels[&child].store.lock().await;
        assert_eq!(store.active_turn_id(), Some("during-open"));
        assert_eq!(
            store.session.as_ref().unwrap().thread_name.as_deref(),
            Some("Edited while opening")
        );
        assert_eq!(store.session.as_ref().unwrap().approval_policy, live_policy);
        let deltas: Vec<_> = store
            .buffer
            .iter()
            .filter_map(|event| match event {
                ThreadBufferedEvent::Notification(n) => match n.as_ref() {
                    ServerNotification::AgentMessageDelta(d) => Some(d.delta.as_str()),
                    _ => None,
                },
                _ => None,
            })
            .collect();
        assert_eq!(deltas, ["first second"]);
    }
    let completed = turn_completed_notification(child, "during-open", TurnStatus::Completed);
    app.handle_app_server_event(
        &server,
        AppServerEvent::ServerNotification(Box::new(completed)),
    )
    .await;
    let tabs = app.sidebar().unwrap().chat_tabs();
    assert_eq!(
        [tabs.choice(/*index*/ 1), tabs.choice(/*index*/ 2)],
        [Some(children[0]), Some(child)]
    );
    assert_eq!(app.active_side_parent_thread_id(), Some(parent));
    assert!(app.threads.agent_navigation.get(&child).is_some());
    let channel = &app.threads.thread_event_channels[&child];
    assert_eq!(channel.attachment(), ThreadEventAttachment::Live);
    {
        let store = channel.store.lock().await;
        let [restored] = store.turns.as_slice() else {
            panic!("expected only the completed child turn");
        };
        assert_eq!(restored.items, expected_child_turn.items);
    }
    drain_app_events(&mut app, &mut tui, &mut server, &mut events).await?;
    let release = KeyEvent::new_with_kind(
        KeyCode::Char('g'),
        KeyModifiers::NONE,
        KeyEventKind::Release,
    );
    boxed_future!(app.handle_tui_event(&mut tui, &mut server, TuiEvent::Key(release))).await?;
    app.chat_widget.insert_str("/rename New name");
    boxed_future!(app.handle_tui_event(
        &mut tui,
        &mut server,
        TuiEvent::Key(KeyCode::Enter.into())
    ))
    .await?;
    drain_app_events(&mut app, &mut tui, &mut server, &mut events).await?;
    // The reopened child participates in keyboard navigation back to its parent.
    let previous = KeyEvent::new(KeyCode::Left, KeyModifiers::ALT);
    boxed_future!(app.handle_tui_event(&mut tui, &mut server, TuiEvent::Key(previous))).await?;
    assert_eq!(app.current_displayed_thread_id(), Some(parent));
    // The name notification still updates the tab after focus returns to the parent.
    drain_app_events(&mut app, &mut tui, &mut server, &mut events).await?;
    loop {
        let event = time::timeout(Duration::from_secs(/*secs*/ 5), server.next_event())
            .await?
            .expect("app-server event stream");
        let renamed = matches!(
            &event.event,
            AppServerEvent::ServerNotification(notification)
                if matches!(notification.as_ref(), ServerNotification::ThreadNameUpdated(update)
                    if update.thread_id == child_id && update.thread_name.as_deref() == Some("New name"))
        );
        app.handle_app_server_event(&server, event.event).await;
        if renamed {
            break;
        }
    }
    app.sidebar_mut().show(
        sidebar::SidebarContent::Chooser,
        sidebar::PaneFocus::Sidebar,
    );
    let frame = side_frame(&mut app, &mut tui, size)?;
    assert!(
        frame.lines().any(|line| line
            .split_once('│')
            .is_some_and(|(_, sidebar)| sidebar.contains("New name"))),
        "{frame}"
    );
    let saved = server
        .list_saved_side_chats(parent, app.config.codex_home.as_path())
        .await?;
    assert_eq!(
        saved
            .iter()
            .find(|chat| chat.id == child)
            .and_then(|chat| chat.name.as_deref()),
        Some("New name")
    );
    let target = sidebar_loading::Target {
        backend_id: server.backend_id(),
        parent,
        child,
    };
    boxed_future!(app.open_saved_chat(&mut tui, &mut server, target)).await?;
    time::timeout(Duration::from_secs(/*secs*/ 5), async {
        while app.current_displayed_thread_id() != Some(child) {
            assert!(
                app.wants_saved_chat(target),
                "saved Side opening was retired"
            );
            let event = app
                .saved_openings
                .next_event(&mut events)
                .await
                .expect("saved chat attachment");
            boxed_future!(app.handle_event(&mut tui, &mut server, event)).await?;
        }
        Ok::<_, color_eyre::Report>(())
    })
    .await??;
    assert_eq!(app.active_side_parent_thread_id(), Some(parent));
    drain_app_events(&mut app, &mut tui, &mut server, &mut events).await?;
    let archive = KeyEvent::new(KeyCode::Char('C'), KeyModifiers::CONTROL);
    boxed_future!(app.handle_tui_event(&mut tui, &mut server, TuiEvent::Key(archive))).await?;
    let frame = side_frame(&mut app, &mut tui, size)?;
    assert!(frame.contains("No, don't archive"), "{frame}");
    assert!(
        frame.contains("This will remove it from Side chats."),
        "{frame}"
    );
    for key in [KeyCode::F(5), KeyCode::Char('g')] {
        boxed_future!(app.handle_tui_event(&mut tui, &mut server, TuiEvent::Key(key.into())))
            .await?;
    }
    assert!(!app.chat_widget.has_active_modal());
    assert_eq!(app.current_displayed_thread_id(), Some(child));
    let rollout = server
        .thread_read(child, /*include_turns*/ false)
        .await?
        .path
        .expect("saved child");
    let destination = app
        .config
        .codex_home
        .join("archived_sessions")
        .join(rollout.file_name().unwrap());
    std::fs::create_dir_all(&destination)?;
    let enter = TuiEvent::Key(KeyCode::Enter.into());
    for blocked in [true, false] {
        side_frame(&mut app, &mut tui, size)?;
        app.chat_widget.insert_str("/archive");
        boxed_future!(app.handle_tui_event(&mut tui, &mut server, enter.clone())).await?;
        drain_app_events(&mut app, &mut tui, &mut server, &mut events).await?;
        let frame = side_frame(&mut app, &mut tui, size)?;
        let warning = frame
            .lines()
            .find_map(|line| line.split_once("This will ").map(|(_, rest)| rest))
            .expect("archive warning");
        let warning = warning.split("  ").next().unwrap().trim();
        if blocked {
            insta::assert_snapshot!(warning, @"remove it from Side chats.");
        }
        for key in [KeyCode::Down, KeyCode::F(5), KeyCode::Char('g')].map(Into::into) {
            boxed_future!(app.handle_tui_event(&mut tui, &mut server, TuiEvent::Key(key))).await?;
        }
        loop {
            let event = time::timeout(Duration::from_secs(/*secs*/ 5), events.recv())
                .await?
                .expect("archive result");
            let finished = matches!(&event, AppEvent::SideChatRemovalFinished { target, .. } if *target == child);
            boxed_future!(app.handle_event(&mut tui, &mut server, event)).await?;
            if finished {
                break;
            }
        }
        assert_eq!(app.current_displayed_thread_id(), Some(parent));
        if blocked {
            assert_eq!(
                app.threads.thread_event_channels[&child].attachment(),
                ThreadEventAttachment::ReplayOnly
            );
            std::fs::remove_dir(&destination)?;
            app.select_agent_thread(&mut tui, &mut server, child)
                .await?;
            assert_eq!(
                app.threads.thread_event_channels[&child].attachment(),
                ThreadEventAttachment::Live
            );
            side_chat_policy_tests::ask(&mut server, &model, child, "After failed archive").await?;
        }
    }
    let saved = server
        .request_view()
        .list_saved_side_chats(parent, app.config.codex_home.as_path())
        .await?;
    for chats in [app.sidebar().unwrap().chat_tabs().choices, saved.as_slice()] {
        assert_eq!(
            chats.iter().map(|chat| chat.id).collect::<Vec<_>>(),
            [children[0]]
        );
    }
    // An archive performed outside this TUI also removes a saved, closed tab from the chooser.
    server.request_view().thread_archive(children[0]).await?;
    loop {
        let event = time::timeout(Duration::from_secs(/*secs*/ 5), server.next_event())
            .await?
            .expect("server event");
        let archived = matches!(&event.event, AppServerEvent::ServerNotification(n)
            if matches!(n.as_ref(), ServerNotification::ThreadArchived(a) if a.thread_id == children[0].to_string()));
        app.handle_app_server_event(&server, event.event).await;
        if archived {
            break;
        }
    }
    drain_app_events(&mut app, &mut tui, &mut server, &mut events).await?;
    assert!(app.sidebar().unwrap().chat_tabs().choices.is_empty());

    let other_attachment: codex_app_server_protocol::ThreadForkResponse = server
        .request_handle()
        .request_typed(ClientRequest::ThreadFork {
            request_id: server.next_request_id(),
            params: codex_app_server_protocol::ThreadForkParams {
                thread_id: parent.to_string(),
                attach_to_source: true,
                exclude_turns: true,
                ..Default::default()
            },
        })
        .await?;
    app.delete_current_thread(&mut tui, &mut server).await?;
    let errors = std::iter::from_fn(|| events.try_recv().ok())
        .filter_map(|event| match event {
            AppEvent::InsertHistoryCell(cell) => {
                Some(lines_to_single_string(&cell.display_lines(/*width*/ 160)))
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    assert!(
        errors
            .iter()
            .any(|message| message.contains("an attachment outside the TUI sidebar")),
        "{errors:?}"
    );
    let ids = [parent, incomplete, children[0], children[1]];
    for id in ids {
        server.thread_read(id, /*include_turns*/ false).await?;
    }

    server
        .thread_delete(ThreadId::from_string(&other_attachment.thread.id)?)
        .await?;
    app.delete_current_thread(&mut tui, &mut server).await?;
    for id in ids {
        let error = server
            .thread_read(id, /*include_turns*/ false)
            .await
            .expect_err("parent deletion removes the saved side chat");
        assert!(
            format!("{error:#}").contains(&format!("thread not loaded: {id}")),
            "{error:#}"
        );
    }
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn select_uncached_agent_thread_still_refreshes_liveness() -> Result<()> {
    let mut app = Box::pin(make_test_app()).await;
    let mut app_server = Box::pin(crate::start_embedded_app_server_for_picker(
        app.chat_widget.config_ref(),
    ))
    .await?;
    let thread_id = ThreadId::new();
    app.threads.agent_navigation.upsert(
        thread_id,
        Some("Ghost".to_string()),
        Some("worker".to_string()),
        /*is_closed*/ false,
    );
    let mut tui = crate::tui::test_support::make_test_tui()?;

    Box::pin(app.select_agent_thread(&mut tui, &mut app_server, thread_id)).await?;

    assert_eq!(app.active_thread_id(), None);
    assert_eq!(app.threads.agent_navigation.get(&thread_id), None);
    app_server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn open_agent_picker_prompts_when_subagents_disabled() -> Result<()> {
    let (mut app, _app_event_rx, _op_rx) = Box::pin(make_test_app_with_channels()).await;
    let mut app_server = Box::pin(crate::start_embedded_app_server_for_picker(
        app.chat_widget.config_ref(),
    ))
    .await
    .expect("embedded app server");
    let _ = app.config.features.disable(Feature::Collab);
    let primary_thread_id = ThreadId::new();
    app.enqueue_primary_thread_session(
        test_thread_session(primary_thread_id, test_path_buf("/tmp/project")),
        Vec::new(),
    )
    .await?;
    let archived_thread_id = ThreadId::new();
    app.upsert_agent_picker_thread(
        archived_thread_id,
        Some("Archived".to_string()),
        Some("worker".to_string()),
        /*is_closed*/ false,
    );
    app.set_agent_picker_thread_visibility(archived_thread_id, AgentPickerThreadVisibility::Hidden);

    Box::pin(app.open_agent_picker(&mut app_server)).await;
    assert_snapshot!(render_bottom_popup(&app.chat_widget, /*width*/ 80), @r###"
          Enable subagents?
    › As  Subagents are disabled in this TUI session.

      gp
        › 1. Yes, enable  Save on the server for new threads without changing
                          this thread
          2. Not now      Keep subagents disabled

          enter select · esc back
    "###);
    Ok(())
}

#[tokio::test]
async fn update_memory_settings_persists_and_updates_widget_config() -> Result<()> {
    let (mut app, _app_event_rx, _op_rx) = Box::pin(make_test_app_with_channels()).await;
    let codex_home = tempdir()?;
    app.config.codex_home = codex_home.path().to_path_buf().abs();
    let mut app_server = Box::pin(crate::start_embedded_app_server_for_picker(&app.config)).await?;

    // Disabling generation outside the TUI must survive changing only "Use memories".
    let path = codex_home.path().join("config.toml");
    std::fs::write(&path, "[memories]\ngenerate_memories = false\n")?;
    Box::pin(app.update_memory_settings_with_app_server(
        &mut app_server,
        /*use_memories*/ false,
        /*generate_memories*/ true,
    ))
    .await;
    let saved = toml::from_str::<TomlValue>(&std::fs::read_to_string(&path)?)?;
    assert_eq!(saved["memories"]["use_memories"].as_bool(), Some(false));
    assert_eq!(
        saved["memories"]["generate_memories"].as_bool(),
        Some(false)
    );

    Box::pin(app.update_memory_settings_with_app_server(
        &mut app_server,
        /*use_memories*/ false,
        /*generate_memories*/ false,
    ))
    .await;

    assert!(!app.config.memories.use_memories);
    assert!(!app.config.memories.generate_memories);
    assert!(!app.chat_widget.config_ref().memories.use_memories);
    assert!(!app.chat_widget.config_ref().memories.generate_memories);

    let config = std::fs::read_to_string(path)?;
    let config_value = toml::from_str::<TomlValue>(&config)?;
    let memories = config_value
        .as_table()
        .and_then(|table| table.get("memories"))
        .and_then(TomlValue::as_table)
        .expect("memories table should exist");
    assert_eq!(
        memories.get("use_memories"),
        Some(&TomlValue::Boolean(false))
    );
    assert_eq!(
        memories.get("generate_memories"),
        Some(&TomlValue::Boolean(false))
    );
    assert!(
        !memories.contains_key("disable_on_external_context")
            && !memories.contains_key("no_memories_if_mcp_or_web_search"),
        "the TUI menu should not write the external-context memory setting"
    );
    app_server.shutdown().await?;
    Ok(())
}

#[test]
fn update_memory_settings_updates_current_thread_memory_mode() -> Result<()> {
    const WORKER_THREADS: usize = 1;
    const TEST_STACK_SIZE_BYTES: usize = 8 * 1024 * 1024;

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(WORKER_THREADS)
        .thread_stack_size(TEST_STACK_SIZE_BYTES)
        .enable_all()
        .build()?;

    runtime.block_on(async {
        let (mut app, _app_event_rx, _op_rx) = Box::pin(make_test_app_with_channels()).await;
        let codex_home = tempdir()?;
        app.config.codex_home = codex_home.path().to_path_buf().abs();
        app.config.sqlite = codex_state::SqliteConfig::new_for_testing(codex_home.path().abs());
        // Seed the previous setting so this test exercises the thread-mode update path.
        app.config.memories.generate_memories = true;

        let mut app_server =
            Box::pin(crate::start_embedded_app_server_for_picker(&app.config)).await?;
        let started = app_server.start_thread(&app.config).await?;
        let thread_id = started.session.thread_id;
        app.bind_thread_view(Some(thread_id));

        Box::pin(app.update_memory_settings_with_app_server(
            &mut app_server,
            /*use_memories*/ true,
            /*generate_memories*/ false,
        ))
        .await;

        let state_db = codex_state::StateRuntime::init(
            codex_state::SqliteConfig::new_for_testing(codex_home.path().abs()),
            app.config.model_provider_id.clone(),
        )
        .await
        .expect("state db should initialize");
        let memory_mode = state_db
            .get_thread_memory_mode(thread_id)
            .await
            .expect("thread memory mode should be readable");
        assert_eq!(memory_mode.as_deref(), Some("disabled"));

        app_server.shutdown().await?;
        Ok(())
    })
}

#[tokio::test]
async fn reset_memories_clears_local_memory_directories() -> Result<()> {
    Box::pin(async {
        let (mut app, _app_event_rx, _op_rx) = Box::pin(make_test_app_with_channels()).await;
        let codex_home = tempdir()?;
        app.config.codex_home = codex_home.path().to_path_buf().abs();
        app.config.sqlite = codex_state::SqliteConfig::new_for_testing(codex_home.path().abs());

        let memory_root = codex_home.path().join(codex_protocol::MEMORIES_DIRECTORY);
        let extensions_root = memory_root.join("extensions");
        std::fs::create_dir_all(memory_root.join("rollout_summaries"))?;
        std::fs::create_dir_all(&extensions_root)?;
        std::fs::write(memory_root.join("memory_summary.md"), "stale memory\n")?;
        std::fs::write(
            memory_root.join("rollout_summaries").join("stale.md"),
            "stale summary\n",
        )?;
        std::fs::write(extensions_root.join("stale.txt"), "stale extension\n")?;

        let mut app_server =
            Box::pin(crate::start_embedded_app_server_for_picker(&app.config)).await?;

        Box::pin(app.reset_memories_with_app_server(&mut app_server)).await;

        assert_eq!(std::fs::read_dir(&memory_root)?.count(), 0);

        app_server.shutdown().await?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn apply_permission_profile_selection_preserves_loader_overrides() -> Result<()> {
    let (mut app, mut app_event_rx, _op_rx) = make_test_app_with_channels().await;
    let codex_home = tempdir()?;
    let selected_config = codex_home.path().join("work.config.toml");
    std::fs::write(
        &selected_config,
        r#"
default_permissions = "locked-down"

[permissions.locked-down.filesystem]
":minimal" = "read"
"#,
    )?;
    app.config.codex_home = codex_home.path().to_path_buf().abs();
    app.loader_overrides.user_config_path = Some(selected_config.abs());
    app.harness_overrides.sandbox_mode = Some(SandboxMode::WorkspaceWrite);
    app.harness_overrides.permission_profile = Some(PermissionProfile::workspace_write());

    app.set_approvals_reviewer_in_app_and_widget(ApprovalsReviewer::AutoReview);
    assert!(
        app.apply_permission_profile_selection(PermissionProfileSelection {
            profile_id: "locked-down".to_string(),
            approval_policy: None,
            approvals_reviewer: None,
            display_label: "locked-down".to_string(),
        })
        .await
    );

    assert_eq!(
        app.config
            .permissions
            .active_permission_profile()
            .as_ref()
            .map(|profile| profile.id.as_str()),
        Some("locked-down")
    );
    assert_eq!(
        app.chat_widget
            .config_ref()
            .permissions
            .active_permission_profile()
            .as_ref()
            .map(|profile| profile.id.as_str()),
        Some("locked-down")
    );
    assert_eq!(
        app.runtime_permission_profile_override,
        Some(RuntimePermissionProfileOverride::from_config(&app.config))
    );
    let mut destination = app.config.clone();
    destination.approvals_reviewer = ApprovalsReviewer::User;
    app.apply_runtime_policy_overrides(&mut destination, RuntimePolicyOverrideScope::ExplicitOnly)?;
    assert_eq!(destination.approvals_reviewer, ApprovalsReviewer::User);
    let op = match app_event_rx.try_recv() {
        Ok(AppEvent::CodexOp(op)) => op,
        other => panic!("expected CodexOp event, got {other:?}"),
    };
    assert_eq!(
        op,
        Op::OverrideTurnContext {
            cwd: None,
            approval_policy: None,
            approvals_reviewer: None,
            permission_profile: Some(app.config.permissions.permission_profile().clone()),
            active_permission_profile: app.config.permissions.active_permission_profile(),
            model: None,
            effort: None,
            summary: None,
            service_tier: None,
            collaboration_mode: None,
        }
    );
    let cell = match app_event_rx.try_recv() {
        Ok(AppEvent::InsertHistoryCell(cell)) => cell,
        other => panic!("expected InsertHistoryCell event, got {other:?}"),
    };
    let rendered = cell
        .display_lines(/*width*/ 120)
        .into_iter()
        .map(|line| line.to_string())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(rendered.contains("Permissions updated to locked-down"));
    Ok(())
}

#[tokio::test]
async fn open_agent_picker_allows_existing_agent_threads_when_feature_is_disabled() -> Result<()> {
    let (mut app, mut app_event_rx, _op_rx) = Box::pin(make_test_app_with_channels()).await;
    let mut app_server = Box::pin(crate::start_embedded_app_server_for_picker(
        app.chat_widget.config_ref(),
    ))
    .await
    .expect("embedded app server");
    let thread_id = ThreadId::new();
    app.threads
        .thread_event_channels
        .insert(thread_id, ThreadEventChannel::new(/*capacity*/ 1));

    Box::pin(app.open_agent_picker(&mut app_server)).await;
    app.chat_widget
        .handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));

    assert_matches!(
        app_event_rx.try_recv(),
        Ok(AppEvent::SelectAgentThread(selected_thread_id)) if selected_thread_id == thread_id
    );
    Ok(())
}

fn added_file_change(path: &str, contents: &str) -> FileUpdateChange {
    FileUpdateChange {
        path: path.to_string(),
        path_uri: None,
        kind: PatchChangeKind::Add,
        diff: contents.to_string(),
    }
}

#[tokio::test]
async fn inactive_thread_url_elicitation_routes_to_app_link() {
    let app = make_test_app().await;
    let thread_id = ThreadId::new();
    let request = ServerRequest::McpServerElicitationRequest {
        request_id: AppServerRequestId::Integer(9),
        params: McpServerElicitationRequestParams {
            environment_id: None,
            thread_id: thread_id.to_string(),
            turn_id: Some("turn-auth".to_string()),
            server_name: "payments".to_string(),
            request: McpServerElicitationRequest::Url {
                meta: None,
                message: "Review the payment details to continue.".to_string(),
                url: "https://payments.example/checkout/123".to_string(),
                elicitation_id: "payment-123".to_string(),
            },
        },
    };

    let Some(ThreadInteractiveRequest::AppLink(params)) = app
        .interactive_request_for_thread_request(thread_id, &request)
        .await
        .expect("valid localized paths")
    else {
        panic!("expected app link request");
    };

    assert_eq!(params.title, "Action required");
    assert_eq!(params.description, Some("Server: payments".to_string()));
    assert_eq!(params.url, "https://payments.example/checkout/123");
    assert_eq!(
        params.elicitation_target,
        Some(crate::bottom_pane::AppLinkElicitationTarget {
            thread_id,
            server_name: "payments".to_string(),
            request_id: AppServerRequestId::Integer(9),
        })
    );
}

#[tokio::test]
async fn inactive_thread_invalid_url_elicitation_is_declined() {
    let (app, mut app_event_rx, _op_rx) = make_test_app_with_channels().await;
    let thread_id = ThreadId::new();
    let request = ServerRequest::McpServerElicitationRequest {
        request_id: AppServerRequestId::Integer(10),
        params: McpServerElicitationRequestParams {
            environment_id: None,
            thread_id: thread_id.to_string(),
            turn_id: Some("turn-auth".to_string()),
            server_name: "payments".to_string(),
            request: McpServerElicitationRequest::Url {
                meta: None,
                message: "Review the payment details to continue.".to_string(),
                url: "http://payments.example/checkout/123".to_string(),
                elicitation_id: "payment-123".to_string(),
            },
        },
    };

    assert!(
        app.interactive_request_for_thread_request(thread_id, &request)
            .await
            .expect("valid localized paths")
            .is_none()
    );
    assert_matches!(
        app_event_rx.try_recv(),
        Ok(AppEvent::SubmitThreadOp {
            thread_id: op_thread_id,
            op: Op::ResolveElicitation {
                server_name,
                request_id: AppServerRequestId::Integer(10),
                decision: codex_app_server_protocol::McpServerElicitationAction::Decline,
                content: None,
                meta: None,
            },
        }) if op_thread_id == thread_id && server_name == "payments"
    );
}

#[tokio::test]
async fn inactive_thread_started_notification_initializes_replay_session() -> Result<()> {
    let mut app = make_test_app().await;
    app.chat_widget
        .set_feature_enabled(Feature::CliDaybreak, /*enabled*/ true);
    set_chatgpt_auth(&mut app.chat_widget);
    let mut model = crate::test_support::TEST_MODEL_PRESETS[0].clone();
    model.model = "gpt-agent".into();
    model.available_access_programs = Some(codex_protocol::openai_models::ModelAccessPrograms {
        daybreak_availability: Default::default(),
        has_unknown_cyber_programs: false,
        cyber: vec![codex_protocol::turn_input::CyberAccessProgram::DaybreakBlue],
    });
    crate::chatwidget::tests::helpers::set_test_model_catalog(&mut app.chat_widget, vec![model]);
    let temp_dir = tempdir()?;
    let main_thread_id =
        ThreadId::from_string("00000000-0000-0000-0000-000000000101").expect("valid thread");
    let agent_thread_id =
        ThreadId::from_string("00000000-0000-0000-0000-000000000202").expect("valid thread");
    let primary_cwd = test_path_buf("/tmp/main").abs();
    let shared_root = test_path_buf("/tmp/shared").abs();
    let primary_session = ThreadSessionState {
        read_only_history: true,
        collaboration_mode: Some(Box::new(CollaborationMode {
            mode: codex_protocol::config_types::ModeKind::Plan,
            settings: codex_protocol::config_types::Settings {
                model: "parent-model".into(),
                reasoning_effort: Some(ReasoningEffortConfig::High),
                developer_instructions: None,
            },
        })),
        daybreak_enabled: false,
        environment_host: ThreadEnvironmentHost::Local,
        approval_policy: AskForApproval::OnRequest,
        permission_profile: PermissionProfile::workspace_write(),
        runtime_workspace_roots: vec![primary_cwd.clone().into(), shared_root.clone().into()],
        ..test_thread_session(main_thread_id, primary_cwd.to_path_buf())
    };

    app.primary_thread_id = Some(main_thread_id);
    app.bind_thread_view(Some(main_thread_id));
    app.threads.thread_event_channels.insert(
        main_thread_id,
        ThreadEventChannel::new_with_session(
            /*capacity*/ 4,
            primary_session.clone(),
            Vec::new(),
        ),
    );

    let rollout_path = temp_dir.path().join("agent-rollout.jsonl");
    app.enqueue_thread_notification(
        agent_thread_id,
        ServerNotification::ThreadStarted(ThreadStartedNotification {
            thread: Thread {
                originator: None,
                environments: Some(vec![codex_app_server_protocol::ThreadEnvironment {
                    environment_id: "remote".to_string(),
                    cwd: codex_utils_path_uri::LegacyAppPathString::from_string("/executor/agent"),
                    runtime_workspace_roots: Vec::new(),
                }]),
                id: agent_thread_id.to_string(),
                extra: None,
                session_id: agent_thread_id.to_string(),
                forked_from_id: None,
                attached_to_thread_id: None,
                parent_thread_id: None,
                preview: "agent thread".to_string(),
                ephemeral: false,
                section: None,
                section_entered_at: None,
                project_id: None,
                daybreak_enabled: Some(true),
                daybreak_program_propagation_enrolled: None,
                history_mode: Default::default(),
                model_provider: "openai".to_string(),
                model: Some("gpt-agent".to_string()),
                reasoning_effort: Some(ReasoningEffortConfig::Low),
                created_at: 1,
                updated_at: 2,
                recency_at: Some(2),
                status: codex_app_server_protocol::ThreadStatus::Idle,
                path: Some(rollout_path.clone()),
                cwd: test_path_buf("/tmp/agent").abs().into(),
                cli_version: "0.0.0".to_string(),
                source: codex_app_server_protocol::SessionSource::Unknown,
                can_accept_direct_input: None,
                thread_source: None,
                agent_nickname: Some("Robie".to_string()),
                agent_role: Some("observer".to_string()),
                git_info: None,
                name: Some("agent thread".to_string()),
                turns: Vec::new(),
            },
        }),
    )
    .await?;

    let session = app
        .threads
        .thread_event_channels
        .get(&agent_thread_id)
        .expect("agent thread channel")
        .store
        .lock()
        .await
        .session
        .take()
        .expect("inferred session");

    assert!(!session.read_only_history);
    assert_eq!(session.thread_id, agent_thread_id);
    assert!(session.daybreak_enabled);
    assert_eq!(session.environment_host, ThreadEnvironmentHost::Remote);
    assert_eq!(session.thread_name, Some("agent thread".to_string()));
    assert_eq!(session.model, "gpt-agent");
    assert_eq!(session.model_provider_id, "openai");
    assert_eq!(session.approval_policy, primary_session.approval_policy);
    assert_eq!(session.cwd.to_path_buf(), test_path_buf("/tmp/agent"));
    assert_eq!(
        session.runtime_workspace_roots,
        vec![test_path_buf("/tmp/agent").abs().into(), shared_root.into()]
    );
    assert_eq!(session.rollout_path, Some(rollout_path));
    assert_eq!(
        app.threads.agent_navigation.get(&agent_thread_id),
        Some(&AgentPickerThreadEntry {
            agent_nickname: Some("Robie".to_string()),
            agent_role: Some("observer".to_string()),
            agent_path: None,
            is_running: false,
            is_closed: false,
        })
    );

    app.chat_widget.handle_thread_session(session);
    let state = serde_json::to_value(app.chat_widget.statusline_state())?;
    let thread = &state["thread"];
    assert_eq!(thread["workspace"]["cwd"], "/executor/agent");
    assert_eq!(thread["model"]["id"], "gpt-agent");
    assert_eq!(thread["model"]["reasoning_level"], "low");
    assert_eq!(thread["model"]["access_program"], "daybreak_blue");
    assert!(thread["model"].get("service_tier").is_none());
    assert!(thread.get("approval").is_none());
    assert!(thread.get("permissions").is_none());

    Ok(())
}

#[tokio::test]
async fn inactive_thread_started_notification_preserves_primary_model_when_path_missing()
-> Result<()> {
    let mut app = make_test_app().await;
    let main_thread_id =
        ThreadId::from_string("00000000-0000-0000-0000-000000000301").expect("valid thread");
    let agent_thread_id =
        ThreadId::from_string("00000000-0000-0000-0000-000000000302").expect("valid thread");
    let primary_cwd = test_path_buf("/tmp/main").abs();
    let primary_session = ThreadSessionState {
        approval_policy: AskForApproval::OnRequest,
        permission_profile: PermissionProfile::workspace_write(),
        runtime_workspace_roots: vec![primary_cwd.clone().into()],
        ..test_thread_session(main_thread_id, primary_cwd.to_path_buf())
    };

    app.primary_thread_id = Some(main_thread_id);
    app.bind_thread_view(Some(main_thread_id));
    app.threads.thread_event_channels.insert(
        main_thread_id,
        ThreadEventChannel::new_with_session(
            /*capacity*/ 4,
            primary_session.clone(),
            Vec::new(),
        ),
    );

    app.enqueue_thread_notification(
        agent_thread_id,
        ServerNotification::ThreadStarted(ThreadStartedNotification {
            thread: Thread {
                originator: None,
                environments: None,
                id: agent_thread_id.to_string(),
                extra: None,
                session_id: agent_thread_id.to_string(),
                forked_from_id: None,
                attached_to_thread_id: None,
                parent_thread_id: None,
                preview: "agent thread".to_string(),
                ephemeral: false,
                section: None,
                section_entered_at: None,
                project_id: None,
                daybreak_enabled: None,
                daybreak_program_propagation_enrolled: None,
                history_mode: Default::default(),
                model_provider: "agent-provider".to_string(),
                model: None,
                reasoning_effort: None,
                created_at: 1,
                updated_at: 2,
                recency_at: Some(2),
                status: codex_app_server_protocol::ThreadStatus::Idle,
                path: None,
                cwd: test_path_buf("/tmp/agent").abs().into(),
                cli_version: "0.0.0".to_string(),
                source: codex_app_server_protocol::SessionSource::Unknown,
                can_accept_direct_input: None,
                thread_source: None,
                agent_nickname: Some("Robie".to_string()),
                agent_role: Some("observer".to_string()),
                git_info: None,
                name: Some("agent thread".to_string()),
                turns: Vec::new(),
            },
        }),
    )
    .await?;

    let session = app
        .threads
        .thread_event_channels
        .get(&agent_thread_id)
        .expect("agent thread channel")
        .store
        .lock()
        .await
        .session
        .take()
        .expect("inferred session");
    assert_eq!(session.model, primary_session.model);

    app.chat_widget.handle_thread_session(session);
    let state = serde_json::to_value(app.chat_widget.statusline_state())?;
    assert_eq!(state["thread"]["model"]["id"], primary_session.model);
    Ok(())
}

/// `thread/read` is metadata/replay hydration and does not return a fresh
/// server-authored `PermissionProfile`, so it must not reuse the cached primary
/// session profile after swapping in the read thread's cwd.
#[tokio::test]
async fn thread_read_session_state_does_not_reuse_primary_permission_profile() {
    let mut app = make_test_app().await;
    let main_thread_id =
        ThreadId::from_string("00000000-0000-0000-0000-000000000401").expect("valid thread");
    let read_thread_id =
        ThreadId::from_string("00000000-0000-0000-0000-000000000402").expect("valid thread");
    let primary_cwd = test_path_buf("/tmp/main").abs();
    let primary_session = ThreadSessionState {
        approval_policy: AskForApproval::OnRequest,
        permission_profile: PermissionProfile::workspace_write(),
        runtime_workspace_roots: vec![primary_cwd.clone().into()],
        ..test_thread_session(main_thread_id, primary_cwd.to_path_buf())
    };

    let thread = Thread {
        originator: None,
        environments: None,
        id: read_thread_id.to_string(),
        extra: None,
        session_id: read_thread_id.to_string(),
        forked_from_id: None,
        attached_to_thread_id: None,
        parent_thread_id: None,
        preview: "read thread".to_string(),
        ephemeral: false,
        section: None,
        section_entered_at: None,
        project_id: None,
        daybreak_enabled: None,
        daybreak_program_propagation_enrolled: None,
        history_mode: Default::default(),
        model_provider: "read-provider".to_string(),
        model: Some("server-reported-model".to_string()),
        reasoning_effort: None,
        created_at: 1,
        updated_at: 2,
        recency_at: Some(2),
        status: codex_app_server_protocol::ThreadStatus::Idle,
        path: None,
        cwd: test_path_buf("/tmp/read").abs().into(),
        cli_version: "0.0.0".to_string(),
        source: codex_app_server_protocol::SessionSource::Unknown,
        can_accept_direct_input: None,
        thread_source: None,
        agent_nickname: None,
        agent_role: None,
        git_info: None,
        name: Some("read thread".to_string()),
        turns: Vec::new(),
    };

    let cold_session = app
        .session_state_for_thread_read(read_thread_id, &thread, thread.cwd.to_inferred_path_uri())
        .await;
    assert!(cold_session.read_only_history);

    app.enqueue_primary_thread_session(primary_session, Vec::new())
        .await
        .unwrap();
    app.chat_widget
        .set_permission_profile_with_active_profile(
            PermissionProfile::read_only(),
            /*active_permission_profile*/ None,
        )
        .unwrap();
    let session = app
        .session_state_for_thread_read(read_thread_id, &thread, thread.cwd.to_inferred_path_uri())
        .await;

    assert!(session.read_only_history);
    assert_eq!(session.thread_id, read_thread_id);
    assert_eq!(session.model, "server-reported-model");
    assert_eq!(session.cwd.to_path_buf(), test_path_buf("/tmp/read"));
    assert_eq!(
        session.runtime_workspace_roots,
        vec![test_path_buf("/tmp/read").abs().into()]
    );
    let expected_permission_profile = app
        .chat_widget
        .config_ref()
        .permissions
        .permission_profile()
        .clone();
    assert_eq!(
        session.permission_profile, expected_permission_profile,
        "thread/read does not return fresh server permissions; the fallback profile must use the \
         active widget permissions rather than reusing the cached primary session profile"
    );

    app.enqueue_primary_thread_session(session, Vec::new())
        .await
        .expect("switch to read thread");
    assert_eq!(app.chat_widget.current_model(), "server-reported-model");
}

#[test]
fn agent_picker_item_name_snapshot() {
    let thread_id =
        ThreadId::from_string("00000000-0000-0000-0000-000000000123").expect("valid thread id");
    let snapshot = [
        format!(
            "{} | {}",
            format_agent_picker_item_name(
                Some("Robie"),
                Some("observer"),
                /*is_primary*/ true
            ),
            thread_id
        ),
        format!(
            "{} | {}",
            format_agent_picker_item_name(
                Some("Robie"),
                Some("observer"),
                /*is_primary*/ false
            ),
            thread_id
        ),
        format!(
            "{} | {}",
            format_agent_picker_item_name(
                Some("Robie"),
                /*agent_role*/ None,
                /*is_primary*/ false
            ),
            thread_id
        ),
        format!(
            "{} | {}",
            format_agent_picker_item_name(
                /*agent_nickname*/ None,
                Some("observer"),
                /*is_primary*/ false
            ),
            thread_id
        ),
        format!(
            "{} | {}",
            format_agent_picker_item_name(
                /*agent_nickname*/ None, /*agent_role*/ None, /*is_primary*/ false
            ),
            thread_id
        ),
    ]
    .join("\n");
    assert_app_snapshot!("agent_picker_item_name", snapshot);
}

#[tokio::test]
async fn side_fork_config_is_ephemeral_and_appends_developer_guardrails() {
    let app = make_test_app().await;
    let original_approval_policy = app.config.permissions.approval_policy.value();
    let original_permission_profile = app.config.permissions.effective_permission_profile();

    let mut fork_config = app.side_fork_config();
    crate::app_server_session::SideChatStorage::Temporary.configure_fork(&mut fork_config);

    assert!(fork_config.ephemeral);
    assert_eq!(
        fork_config.permissions.approval_policy.value(),
        original_approval_policy
    );
    assert_eq!(
        fork_config.permissions.effective_permission_profile(),
        original_permission_profile
    );
    let developer_instructions = fork_config
        .developer_instructions
        .as_deref()
        .expect("side developer instructions");
    assert!(
        developer_instructions.contains("You are in a side conversation, not the main thread.")
    );
    assert!(
        developer_instructions
            .contains("inherited fork history is provided only as reference context")
    );
    assert!(
        developer_instructions.contains(
            "Only instructions submitted after the side-conversation boundary are active"
        )
    );
    assert!(developer_instructions.contains("Do not continue, execute, or complete any task"));
    assert!(
        developer_instructions
            .contains("External tools may be available according to this thread's current")
    );
    assert!(
        developer_instructions
            .contains("Any MCP or external tool calls or outputs visible in the inherited")
    );
    assert!(app.transcript_cells.is_empty());
}

#[tokio::test]
async fn side_fork_config_inherits_parent_thread_runtime_settings() {
    let mut app = make_test_app().await;
    app.config.model = Some("persisted-default-model".to_string());
    app.config.model_reasoning_effort = Some(ReasoningEffortConfig::Low);

    let parent_service_tier = ServiceTier::Fast.request_value();
    let parent_permission_profile = PermissionProfile::workspace_write();
    app.chat_widget.set_model("parent-thread-model");
    app.chat_widget
        .set_reasoning_effort(Some(ReasoningEffortConfig::High));
    app.chat_widget
        .set_service_tier(Some(parent_service_tier.to_string()));
    app.chat_widget
        .set_approval_policy(AskForApproval::OnRequest);
    app.chat_widget
        .set_permission_profile_from_session_snapshot(PermissionProfileSnapshot::legacy(
            parent_permission_profile.clone(),
        ))
        .expect("test permission profile should be accepted");
    app.chat_widget
        .set_approvals_reviewer(ApprovalsReviewer::AutoReview);

    let fork_config = app.side_fork_config();

    assert_eq!(
        (
            fork_config.model.as_deref(),
            fork_config.model_reasoning_effort,
            fork_config.service_tier.as_deref(),
            fork_config.permissions.approval_policy.value(),
            fork_config.permissions.permission_profile(),
            fork_config.approvals_reviewer,
        ),
        (
            Some("parent-thread-model"),
            Some(ReasoningEffortConfig::High),
            Some(parent_service_tier),
            AskForApproval::OnRequest.to_core(),
            &parent_permission_profile,
            ApprovalsReviewer::AutoReview,
        )
    );
}

#[tokio::test]
async fn side_start_block_message_rejects_nested_side() {
    let mut app = make_test_app().await;
    assert_eq!(
        app.side_start_block_message(),
        Some("'/side' is unavailable until the main thread is ready.")
    );

    app.primary_thread_id = Some(ThreadId::new());
    assert_eq!(app.side_start_block_message(), None);

    let parent_thread_id = ThreadId::new();
    let side_thread_id = ThreadId::new();
    app.threads
        .side_threads
        .insert(side_thread_id, SideThreadState::new(parent_thread_id));

    app.bind_thread_view(Some(parent_thread_id));
    assert_eq!(app.side_start_block_message(), None);

    app.bind_thread_view(Some(side_thread_id));
    assert_eq!(
        app.side_start_block_message(),
        Some(
            "A side conversation is already open. Press ctrl + c to return before starting another."
        )
    );

    app.threads.side_threads.remove(&side_thread_id);
    assert_eq!(app.side_start_block_message(), None);
}

#[tokio::test]
async fn side_parent_status_tracks_parent_turn_lifecycle() -> Result<()> {
    let mut app = make_test_app().await;
    let parent_thread_id = ThreadId::new();
    let side_thread_id = ThreadId::new();
    app.primary_thread_id = Some(parent_thread_id);
    app.bind_thread_view(Some(side_thread_id));
    app.threads
        .side_threads
        .insert(side_thread_id, SideThreadState::new(parent_thread_id));

    app.enqueue_thread_notification(
        parent_thread_id,
        turn_completed_notification(parent_thread_id, "turn-1", TurnStatus::Completed),
    )
    .await?;
    assert_eq!(
        app.threads
            .side_threads
            .get(&side_thread_id)
            .and_then(|state| state.parent_status),
        Some(SideParentStatus::Finished)
    );

    app.enqueue_thread_notification(
        parent_thread_id,
        turn_started_notification(parent_thread_id, "turn-2"),
    )
    .await?;
    assert_eq!(
        app.threads
            .side_threads
            .get(&side_thread_id)
            .and_then(|state| state.parent_status),
        None
    );

    app.enqueue_thread_notification(
        parent_thread_id,
        turn_completed_notification(parent_thread_id, "turn-2", TurnStatus::Failed),
    )
    .await?;
    assert_eq!(
        app.threads
            .side_threads
            .get(&side_thread_id)
            .and_then(|state| state.parent_status),
        Some(SideParentStatus::Failed)
    );

    Ok(())
}

#[tokio::test]
async fn side_thread_snapshot_hides_forked_parent_transcript() {
    let parent_thread_id = ThreadId::new();
    let side_thread_id = ThreadId::new();
    let mut store = ThreadEventStore::new(/*capacity*/ 4);
    let session = ThreadSessionState {
        daybreak_enabled: false,
        environment_host: crate::thread_environment_host::ThreadEnvironmentHost::Local,
        forked_from_id: Some(parent_thread_id),
        fork_parent_title: None,
        ..test_thread_session(side_thread_id, test_path_buf("/tmp/side"))
    };
    let parent_turn = test_turn(
        "parent-turn",
        TurnStatus::Completed,
        vec![ThreadItemPayload::UserMessage {
            id: "parent-user".to_string(),
            client_id: None,
            content: vec![AppServerUserInput::Text {
                text: "parent prompt should stay hidden".to_string(),
                text_elements: Vec::new(),
            }],
        }],
    );

    App::install_side_thread_snapshot(&mut store, session, vec![parent_turn]);

    let stored_session = store.session.as_ref().expect("side session");
    assert_eq!(stored_session.thread_id, side_thread_id);
    assert_eq!(stored_session.forked_from_id, None);
    assert_eq!(store.turns, Vec::<Turn>::new());
    assert_eq!(store.active_turn_id(), None);
}

#[tokio::test]
async fn side_thread_snapshot_does_not_refresh_from_fork_history() {
    let mut app = make_test_app().await;
    let parent_thread_id = ThreadId::new();
    let side_thread_id = ThreadId::new();
    app.threads
        .side_threads
        .insert(side_thread_id, SideThreadState::new(parent_thread_id));

    let mut store = ThreadEventStore::new(/*capacity*/ 4);
    store.inferred_session = true;
    store.session = Some(ThreadSessionState {
        rollout_path: None,
        ..test_thread_session(side_thread_id, test_path_buf("/tmp/side"))
    });

    assert!(!app.should_refresh_snapshot_session(
        side_thread_id,
        /*is_replay_only*/ false,
        &store
    ));
}

#[tokio::test]
async fn side_thread_snapshot_skips_session_header_preamble() {
    let (mut app, mut app_event_rx, _op_rx) = make_test_app_with_channels().await;
    while app_event_rx.try_recv().is_ok() {}

    let parent_thread_id = ThreadId::new();
    let side_thread_id = ThreadId::new();
    app.primary_thread_id = Some(parent_thread_id);
    app.threads
        .side_threads
        .insert(side_thread_id, SideThreadState::new(parent_thread_id));

    let snapshot = ThreadEventSnapshot {
        output_tps: None,
        inferred_session: false,
        delegated_turns: Vec::new(),
        session: Some(ThreadSessionState {
            daybreak_enabled: false,
            environment_host: crate::thread_environment_host::ThreadEnvironmentHost::Local,
            forked_from_id: Some(parent_thread_id),
            fork_parent_title: None,
            ..test_thread_session(side_thread_id, test_path_buf("/tmp/side"))
        }),
        turns: Vec::new(),
        events: Vec::new(),
        active_reasoning_item: None,
        reasoning_state: Default::default(),
        latest_turn_id: None,
        input_state: None,
    };

    app.replay_thread_snapshot(snapshot, /*resume_restored_queue*/ false);

    let mut rendered_cells = Vec::new();
    while let Ok(event) = app_event_rx.try_recv() {
        if let AppEvent::InsertHistoryCell(cell) = event {
            rendered_cells.push(lines_to_single_string(&cell.display_lines(/*width*/ 120)));
        }
    }
    assert_eq!(app.chat_widget.thread_id(), Some(side_thread_id));
    assert_eq!(rendered_cells, Vec::<String>::new());
    assert_eq!(
        app.chat_widget.active_cell_transcript_lines(/*width*/ 120),
        None
    );
}

#[tokio::test]
async fn primary_thread_ignores_child_mcp_startup_notifications() {
    let (mut app, mut app_event_rx, _op_rx) = make_test_app_with_channels().await;
    while app_event_rx.try_recv().is_ok() {}
    let sentry_config = toml::from_str::<toml::Value>("command = 'true'")
        .expect("test MCP config should parse")
        .try_into()
        .expect("test MCP config should deserialize");
    app.config
        .mcp_servers
        .set(std::collections::HashMap::from([(
            "sentry".to_string(),
            sentry_config,
        )]))
        .expect("test MCP servers should accept any configuration");
    let app_server = crate::start_embedded_app_server_for_picker(app.chat_widget.config_ref())
        .await
        .expect("embedded app server");
    let parent_thread_id = ThreadId::new();
    let child_thread_id = ThreadId::new();
    app.primary_thread_id = Some(parent_thread_id);
    app.bind_thread_view(Some(parent_thread_id));
    app.upsert_agent_picker_thread(
        child_thread_id,
        /*agent_nickname*/ None,
        /*agent_role*/ None,
        /*is_closed*/ false,
    );

    app.handle_app_server_event(
        &app_server,
        codex_app_server_client::AppServerEvent::ServerNotification(Box::new(
            ServerNotification::McpServerStatusUpdated(McpServerStatusUpdatedNotification {
                environment_id: None,
                thread_id: Some(child_thread_id.to_string()),
                name: "sentry".to_string(),
                status: McpServerStartupState::Failed,
                duration_ms: None,
                error: Some("sentry is not logged in".to_string()),
                failure_reason: None,
            }),
        )),
    )
    .await;

    assert!(app_event_rx.try_recv().is_err());
    let store = Arc::clone(&app.threads.thread_event_channels[&child_thread_id].store);
    let mut history = store.lock().await;
    assert!(
        matches!(
            history.snapshot().events.as_slice(),
            [ThreadBufferedEvent::Notification(notification)]
                if matches!(
                    notification.as_ref(),
                    ServerNotification::McpServerStatusUpdated(_)
                )
        ),
        "child MCP startup notification should be buffered for the child thread"
    );

    app.apply_refreshed_snapshot_thread(
        child_thread_id,
        AppServerStartedThread {
            session: test_thread_session(child_thread_id, test_path_buf("/tmp/child")),
            turns: Vec::new(),
            blocks_direct_input: false,
            task_tools_available: false,
        },
        &mut history,
    );
    let child_snapshot = history.history_snapshot();
    drop(history);
    app.replay_thread_snapshot(child_snapshot, /*resume_restored_queue*/ false);

    let mut rendered_cells = Vec::new();
    while let Ok(event) = app_event_rx.try_recv() {
        if let AppEvent::InsertHistoryCell(cell) = event {
            rendered_cells.push(lines_to_single_string(
                &cell.transcript_lines(/*width*/ 120),
            ));
        }
    }
    let rendered = rendered_cells.join("\n");
    assert_eq!(app.chat_widget.thread_id(), Some(child_thread_id));
    assert_eq!(rendered.matches("sentry is not logged in").count(), 1);
    assert_eq!(
        rendered
            .matches("MCP startup incomplete (failed: sentry)")
            .count(),
        1
    );
}

#[tokio::test]
async fn active_side_thread_renders_live_mcp_startup_notifications() {
    let (mut app, mut app_event_rx, _op_rx) = make_test_app_with_channels().await;
    while app_event_rx.try_recv().is_ok() {}
    app.config
        .features
        .enable(Feature::McpLazyStdioStartup)
        .unwrap();
    app.config
        .mcp_servers
        .set(
            toml::from_str(
                r#"
        [first]
        command = "first"
        required = true
        [client_only]
        command = "client-only"
        required = true
    "#,
            )
            .unwrap(),
        )
        .unwrap();
    let app_server = crate::start_embedded_app_server_for_picker(app.chat_widget.config_ref())
        .await
        .expect("embedded app server");
    let parent_thread_id = ThreadId::new();
    let side_thread_id = ThreadId::new();
    app.primary_thread_id = Some(parent_thread_id);
    app.threads
        .side_threads
        .insert(side_thread_id, SideThreadState::new(parent_thread_id));
    app.ensure_thread_channel(side_thread_id);
    app.activate_thread_channel(side_thread_id).await;
    app.replay_thread_snapshot(
        ThreadEventSnapshot {
            output_tps: None,
            inferred_session: false,
            delegated_turns: Vec::new(),
            session: Some(test_thread_session(
                side_thread_id,
                test_path_buf("/tmp/side"),
            )),
            turns: Vec::new(),
            events: Vec::new(),
            active_reasoning_item: None,
            reasoning_state: Default::default(),
            latest_turn_id: None,
            input_state: None,
        },
        /*resume_restored_queue*/ false,
    );
    app.sync_side_thread_ui();

    // The plugin contributes sentry, so it is absent from the explicit server list.
    for (name, status, busy) in [
        ("first", McpServerStartupState::Starting, true),
        ("second", McpServerStartupState::Starting, true),
        ("first", McpServerStartupState::Ready, true),
        ("second", McpServerStartupState::Ready, false),
        ("sentry", McpServerStartupState::Starting, true),
        ("sentry", McpServerStartupState::Failed, false),
    ] {
        app.handle_app_server_event(
            &app_server,
            codex_app_server_client::AppServerEvent::ServerNotification(Box::new(
                ServerNotification::McpServerStatusUpdated(McpServerStatusUpdatedNotification {
                    environment_id: None,
                    thread_id: Some(side_thread_id.to_string()),
                    name: name.to_string(),
                    status,
                    duration_ms: None,
                    error: matches!(status, McpServerStartupState::Failed)
                        .then(|| "sentry is not logged in".to_string()),
                    failure_reason: None,
                }),
            )),
        )
        .await;
        let event = app.pop_active_thread_event().expect("startup notification");
        app.handle_thread_event_now(event);
        assert_eq!(
            app.chat_widget.is_task_running_for_test(),
            busy,
            "{name} {status:?}"
        );
    }

    let mut tui = crate::tui::test_support::make_test_tui().expect("test tui");
    let mut rendered_cells = Vec::new();
    while let Ok(event) = app_event_rx.try_recv() {
        if let AppEvent::InsertHistoryCell(cell) = event {
            rendered_cells.push(lines_to_single_string(
                &cell.transcript_lines(/*width*/ 120),
            ));
            app.insert_history_cell(&mut tui, cell);
        }
    }
    assert_eq!(history_cell::warning_count(&app.transcript_cells), 1);
    let rendered = rendered_cells.join("\n");
    assert!(app.chat_widget.side_conversation_active());
    assert_eq!(rendered.matches("sentry is not logged in").count(), 1);
    assert_eq!(
        rendered
            .matches("MCP startup incomplete (failed: sentry)")
            .count(),
        1
    );
}

#[tokio::test]
async fn side_restore_user_message_puts_inline_question_back_in_composer() {
    let mut app = make_test_app().await;
    let user_message = crate::chatwidget::UserMessage::from("side question");

    app.restore_side_user_message(Some(user_message));

    assert_eq!(
        app.chat_widget.composer_text_with_pending(),
        "side question"
    );
}

#[tokio::test]
async fn discard_side_thread_removes_agent_navigation_entry() -> Result<()> {
    Box::pin(async {
        let mut app = make_test_app().await;
        let mut app_server =
            crate::start_embedded_app_server_for_picker(app.chat_widget.config_ref()).await?;
        let mut side_config = app.chat_widget.config_ref().clone();
        side_config.ephemeral = true;
        let started = app_server.start_thread(&side_config).await?;
        let side_thread_id = started.session.thread_id;
        app.threads
            .side_threads
            .insert(side_thread_id, SideThreadState::new(ThreadId::new()));
        app.threads.agent_navigation.upsert(
            side_thread_id,
            Some("Side".to_string()),
            Some("side".to_string()),
            /*is_closed*/ false,
        );

        assert!(
            app.discard_side_thread(&mut app_server, side_thread_id)
                .await
        );

        assert_eq!(app.threads.agent_navigation.get(&side_thread_id), None);
        assert!(!app.threads.side_threads.contains_key(&side_thread_id));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn discard_side_thread_keeps_local_state_when_server_close_fails() -> Result<()> {
    Box::pin(async {
        let mut app = make_test_app().await;
        let mut app_server =
            crate::start_embedded_app_server_for_picker(app.chat_widget.config_ref()).await?;
        let parent_thread_id = ThreadId::new();
        let side_thread_id = ThreadId::new();
        app.bind_thread_view(Some(side_thread_id));
        app.threads
            .side_threads
            .insert(side_thread_id, SideThreadState::new(parent_thread_id));
        app.threads.agent_navigation.upsert(
            side_thread_id,
            Some("Side".to_string()),
            Some("side".to_string()),
            /*is_closed*/ false,
        );

        assert!(
            !app.discard_side_thread(&mut app_server, side_thread_id)
                .await
        );

        assert_eq!(app.active_thread_id(), Some(side_thread_id));
        assert_eq!(
            app.threads
                .side_threads
                .get(&side_thread_id)
                .map(|state| state.parent_thread_id),
            Some(parent_thread_id)
        );
        assert!(app.threads.agent_navigation.get(&side_thread_id).is_some());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn discard_closed_side_thread_removes_local_state_without_server_rpc() {
    let mut app = make_test_app().await;
    let parent_thread_id = ThreadId::new();
    let side_thread_id = ThreadId::new();
    app.bind_thread_view(Some(side_thread_id));
    app.threads
        .side_threads
        .insert(side_thread_id, SideThreadState::new(parent_thread_id));
    app.threads
        .thread_event_channels
        .insert(side_thread_id, ThreadEventChannel::new(/*capacity*/ 4));
    app.threads.agent_navigation.upsert(
        side_thread_id,
        Some("Side".to_string()),
        Some("side".to_string()),
        /*is_closed*/ false,
    );

    app.discard_closed_side_thread(side_thread_id).await;

    assert_eq!(app.active_thread_id(), None);
    assert!(!app.threads.side_threads.contains_key(&side_thread_id));
    assert!(
        !app.threads
            .thread_event_channels
            .contains_key(&side_thread_id)
    );
    assert_eq!(app.threads.agent_navigation.get(&side_thread_id), None);
}

#[tokio::test]
async fn active_non_primary_shutdown_target_returns_none_for_non_shutdown_event() -> Result<()> {
    let mut app = make_test_app().await;
    app.bind_thread_view(Some(ThreadId::new()));
    app.primary_thread_id = Some(ThreadId::new());

    assert_eq!(
        app.active_non_primary_shutdown_target(&ServerNotification::SkillsChanged(
            codex_app_server_protocol::SkillsChangedNotification {},
        )),
        None
    );
    Ok(())
}

#[tokio::test]
async fn active_non_primary_shutdown_target_returns_none_for_primary_thread_shutdown() -> Result<()>
{
    let mut app = make_test_app().await;
    let thread_id = ThreadId::new();
    app.bind_thread_view(Some(thread_id));
    app.primary_thread_id = Some(thread_id);

    assert_eq!(
        app.active_non_primary_shutdown_target(&thread_closed_notification(thread_id)),
        None
    );
    Ok(())
}

#[tokio::test]
async fn active_non_primary_shutdown_target_returns_ids_for_non_primary_shutdown() -> Result<()> {
    let mut app = make_test_app().await;
    let active_thread_id = ThreadId::new();
    let primary_thread_id = ThreadId::new();
    app.bind_thread_view(Some(active_thread_id));
    app.primary_thread_id = Some(primary_thread_id);

    assert_eq!(
        app.active_non_primary_shutdown_target(&thread_closed_notification(active_thread_id)),
        Some((active_thread_id, primary_thread_id))
    );
    Ok(())
}

#[tokio::test]
async fn active_non_primary_shutdown_target_returns_none_when_shutdown_exit_is_pending()
-> Result<()> {
    let mut app = make_test_app().await;
    let active_thread_id = ThreadId::new();
    let primary_thread_id = ThreadId::new();
    app.bind_thread_view(Some(active_thread_id));
    app.primary_thread_id = Some(primary_thread_id);
    app.pending_shutdown_exit_thread_id = Some(active_thread_id);

    assert_eq!(
        app.active_non_primary_shutdown_target(&thread_closed_notification(active_thread_id)),
        None
    );
    Ok(())
}

#[tokio::test]
async fn active_non_primary_shutdown_target_still_switches_for_other_pending_exit_thread()
-> Result<()> {
    let mut app = make_test_app().await;
    let active_thread_id = ThreadId::new();
    let primary_thread_id = ThreadId::new();
    app.bind_thread_view(Some(active_thread_id));
    app.primary_thread_id = Some(primary_thread_id);
    app.pending_shutdown_exit_thread_id = Some(ThreadId::new());

    assert_eq!(
        app.active_non_primary_shutdown_target(&thread_closed_notification(active_thread_id)),
        Some((active_thread_id, primary_thread_id))
    );
    Ok(())
}

async fn render_clear_ui_header_after_long_transcript_for_snapshot() -> String {
    let mut app = make_test_app().await;
    app.config.cwd = test_path_buf("/tmp/project").abs();
    app.chat_widget.set_model("gpt-test");
    app.chat_widget
        .set_reasoning_effort(Some(ReasoningEffortConfig::High));
    let story_part_one = "In the cliffside town of Bracken Ferry, the lighthouse had been dark for \
            nineteen years, and the children were told it was because the sea no longer wanted a \
            guide. Mara, who repaired clocks for a living, found that hard to believe. Every dawn she \
            heard the gulls circling the empty tower, and every dusk she watched ships hesitate at the \
            mouth of the bay as if listening for a signal that never came. When an old brass key fell \
            out of a cracked parcel in her workshop, tagged only with the words 'for the lamp room,' \
            she decided to climb the hill and see what the town had forgotten.";
    let story_part_two = "Inside the lighthouse she found gears wrapped in oilcloth, logbooks filled \
            with weather notes, and a lens shrouded beneath salt-stiff canvas. The mechanism was not \
            broken, only unfinished. Someone had removed the governor spring and hidden it in a false \
            drawer, along with a letter from the last keeper admitting he had darkened the light on \
            purpose after smugglers threatened his family. Mara spent the night rebuilding the clockwork \
            from spare watch parts, her fingers blackened with soot and grease, while a storm gathered \
            over the water and the harbor bells began to ring.";
    let story_part_three = "At midnight the first squall hit, and the fishing boats returned early, \
            blind in sheets of rain. Mara wound the mechanism, set the teeth by hand, and watched the \
            great lens begin to turn in slow, certain arcs. The beam swept across the bay, caught the \
            whitecaps, and reached the boats just as they were drifting toward the rocks below the \
            eastern cliffs. In the morning the town square was crowded with wet sailors, angry elders, \
            and wide-eyed children, but when the oldest captain placed the keeper's log on the fountain \
            and thanked Mara for relighting the coast, nobody argued. By sunset, Bracken Ferry had a \
            lighthouse again, and Mara had more clocks to mend than ever because everyone wanted \
            something in town to keep better time.";

    let user_cell = |text: &str| -> Arc<dyn HistoryCell> {
        Arc::new(UserHistoryCell {
            presentation: Default::default(),
            message: text.to_string(),
            text_elements: Vec::new(),
            local_image_paths: Vec::new(),
            remote_image_urls: Vec::new(),
        }) as Arc<dyn HistoryCell>
    };
    let agent_cell = |text: &str| -> Arc<dyn HistoryCell> {
        Arc::new(AgentMessageCell::new(
            vec![Line::from(text.to_string())],
            /*is_first_line*/ true,
        )) as Arc<dyn HistoryCell>
    };
    let make_header = |is_first| -> Arc<dyn HistoryCell> {
        let session = ThreadSessionState {
            system1_enabled: false,
            system1_revision: 0,
            system1_error: None,
            system1_failure_episode: 0,
            agent_role: None,
            thread_source: None,
            read_only_history: false,
            thread_settings_confirmed: true,
            confirmed_permissions: None,
            default_environment_cwd: None,
            daybreak_enabled: false,
            environment_host: crate::thread_environment_host::ThreadEnvironmentHost::Local,
            thread_id: ThreadId::new(),
            forked_from_id: None,
            fork_parent_title: None,
            thread_name: None,
            model: "gpt-test".to_string(),
            model_provider_id: "test-provider".to_string(),
            service_tier: None,
            approval_policy: AskForApproval::Never,
            approvals_reviewer: ApprovalsReviewer::User,
            permission_profile: PermissionProfile::read_only(),
            active_permission_profile: None,
            cwd: test_path_buf("/tmp/project").abs().into(),
            runtime_workspace_roots: Vec::new(),
            instruction_source_paths: Vec::new(),
            reasoning_effort: Some(ReasoningEffortConfig::High),
            collaboration_mode: None,
            message_history: None,
            network_proxy: None,
            rollout_path: Some(PathBuf::new()),
        };
        Arc::new(new_session_info(
            app.chat_widget.config_ref(),
            &app.local_settings,
            app.chat_widget.current_model(),
            &session.model,
            &session,
            is_first,
            /*tooltip_override*/ None,
            /*auth_plan*/ None,
        )) as Arc<dyn HistoryCell>
    };

    app.transcript_cells = vec![
        make_header(true),
        Arc::new(crate::history_cell::new_info_event(
            "startup tip that used to replay".to_string(),
            /*hint*/ None,
        )) as Arc<dyn HistoryCell>,
        user_cell("Tell me a long story about a town with a dark lighthouse."),
        agent_cell(story_part_one),
        user_cell("Continue the story and reveal why the light went out."),
        agent_cell(story_part_two),
        user_cell("Finish the story with a storm and a resolution."),
        agent_cell(story_part_three),
    ];
    app.has_emitted_history_lines = true;

    let rendered = app
        .clear_ui_header_lines_with_version(/*width*/ 80, "<VERSION>")
        .iter()
        .map(|line| {
            line.spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");

    assert!(
        !rendered.contains("startup tip that used to replay"),
        "clear header should not replay startup notices"
    );
    assert!(
        !rendered.contains("Bracken Ferry"),
        "clear header should not replay prior conversation turns"
    );
    rendered
}

#[tokio::test]
#[cfg_attr(
    target_os = "windows",
    ignore = "snapshot path rendering differs on Windows"
)]
async fn clear_ui_after_long_transcript_snapshots_fresh_header_only() {
    let rendered = render_clear_ui_header_after_long_transcript_for_snapshot().await;
    assert_app_snapshot!("clear_ui_after_long_transcript_fresh_header_only", rendered);
}

#[tokio::test]
async fn ctrl_l_preserves_the_transcript_and_draft_after_clearing_the_screen() -> Result<()> {
    let (mut app, _codex_home, thread_id) =
        pagination_completion_tests::completed_history_app(&["Oldest", "Newest"]).await?;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    let mut app_server = crate::start_embedded_app_server_for_picker(&app.config).await?;
    let started = app_server
        .resume_thread(
            &app.local_settings,
            app.config.clone(),
            thread_id,
            crate::app_server_session::ResumeModelSettings::RestoreFromThread,
        )
        .await?;
    app.enqueue_primary_thread_session(started.session, started.turns)
        .await?;
    app.scrollback_has_older_history = app_server.has_older_history(thread_id);
    assert!(app.scrollback_has_older_history);
    let cursor = app_server
        .begin_older_history_page(thread_id)
        .expect("older page");
    let page = app_server
        .thread_items_page(
            thread_id,
            /*turn_id*/ None,
            Some(cursor.clone()),
            /*limit*/ 100,
        )
        .await?;
    app.chat_widget.set_model("gpt-test");
    app.chat_widget.insert_str("draft survives");
    app.transcript_cells = vec![Arc::new(history_cell::new_user_prompt(
        "Earlier exchange".into(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
    ))];
    tui.set_owned_screen(/*owned*/ true)?;
    let size = ratatui::layout::Size::new(/*width*/ 80, /*height*/ 12);
    app.render_owned_transcript(&mut tui, size)?;
    app.handle_tui_event(
        &mut tui,
        &mut app_server,
        TuiEvent::Key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL)),
    )
    .await?;
    app.render_owned_transcript(&mut tui, size)?;
    app.handle_older_history_page(
        &mut tui,
        &mut app_server,
        thread_id,
        &cursor,
        Ok(page.clone()),
    )
    .await?;
    assert!(app_server.has_older_history(thread_id));
    app.request_owned_history(&mut tui, &mut app_server);
    assert!(!app_server.is_older_history_page_pending(thread_id, &cursor));
    app.insert_history_cell(
        &mut tui,
        Box::new(history_cell::PlainHistoryCell::new(vec![
            "New exchange".into(),
        ])),
    );
    let size = Size::new(/*width*/ 64, /*height*/ 16);
    tui.screen_size_for_event(&TuiEvent::Resize(size))?;
    app.render_owned_transcript(&mut tui, size)?;
    let compact = transcript_composer::buffer_text(
        crate::custom_terminal::test_support::last_rendered_buffer(&tui.terminal),
    );
    assert!(compact.contains("SEN"));
    assert!(compact.contains("New exchange"));
    assert!(!compact.contains("Earlier exchange"));
    let ctrl_t = KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL);
    app.handle_tui_event(&mut tui, &mut app_server, TuiEvent::Key(ctrl_t))
        .await?;
    let area = Rect::new(/*x*/ 0, /*y*/ 0, size.width, size.height);
    let mut buffer = ratatui::buffer::Buffer::empty(area);
    app.render_transcript(area, &mut buffer);
    assert_app_snapshot!(
        "ctrl_l_detailed_transcript",
        transcript_composer::buffer_text(&buffer).trim()
    );

    let home = KeyEvent::new(KeyCode::Home, KeyModifiers::CONTROL);
    app.handle_tui_event(&mut tui, &mut app_server, TuiEvent::Key(home))
        .await?;
    assert_eq!(
        app.transcript_view.history,
        crate::pager_overlay::TranscriptHistoryState::LoadingBeginning
    );
    assert!(app_server.is_older_history_page_pending(thread_id, &cursor));
    app.handle_tui_event(&mut tui, &mut app_server, TuiEvent::Key(ctrl_t))
        .await?;
    app.handle_older_history_page(&mut tui, &mut app_server, thread_id, &cursor, Ok(page))
        .await?;
    for event in [TuiEvent::Draw, TuiEvent::Key(home)] {
        app.handle_tui_event(&mut tui, &mut app_server, event)
            .await?;
        app.render_owned_transcript(&mut tui, size)?;
        let compact = transcript_composer::buffer_text(
            crate::custom_terminal::test_support::last_rendered_buffer(&tui.terminal),
        );
        assert!(!compact.contains("Earlier exchange"));
    }
    // Native scrollback replay uses a separate renderer when the terminal changes width.
    app.local_settings.tui.terminal_resize_reflow_max_rows = None;
    let replay = app
        .render_transcript_lines_for_reflow(size.width)
        .lines
        .iter()
        .map(rendered_line_text)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(replay.contains("New exchange"));
    assert!(!replay.contains("Earlier exchange"));
    assert_eq!(
        app.chat_widget.composer_text_with_pending(),
        "draft survives"
    );
    assert!(tui.is_owned_screen());
    tui.set_owned_screen(/*owned*/ false)?;
    app_server.shutdown().await?;
    Ok(())
}

async fn make_test_app() -> Box<App> {
    let (mut chat_widget, app_event_tx, _rx, _op_rx) =
        boxed_future!(make_chatwidget_manual_with_sender()).await;
    let test_codex_home = chat_widget.test_codex_home.take();
    let config = chat_widget.config_ref().clone();
    let file_search = FileSearchManager::new(config.cwd.to_path_buf(), app_event_tx.clone());
    let model = get_model_offline_for_tests(config.model.as_deref());
    let session_telemetry = test_session_telemetry(&config, model.as_str());

    Box::new(App {
        statusline_picker: None,
        provider_writes: HashMap::new(),
        feature_write_lock: Arc::default(),
        config_notification_test_generation: 0,
        config_notification_test_pending: None,
        model_catalog: chat_widget.model_catalog(),
        session_telemetry,
        backend_event_generations: HashMap::new(),
        app_event_tx,
        model_offers: Default::default(),
        thread_views: ThreadViews::new(Default::default(), chat_widget),
        workspace_command_runner: None,
        backend_preference_context: backend_selection::BackendPreferenceContext::new(
            &config,
            Some(config.cwd.to_path_buf()),
        ),
        launch_cwd: config.cwd.to_path_buf(),
        runtime_working_directory_override: None,
        local_settings: crate::test_support::client_settings(&config),
        config,
        cli_kv_overrides: Vec::new(),
        harness_overrides: ConfigOverrides::default(),
        loader_overrides: LoaderOverrides::without_managed_config_for_tests(),
        cloud_config_bundle: CloudConfigBundleLoader::default(),
        runtime_approval_policy_override: None,
        runtime_approvals_reviewer_override: None,
        runtime_permission_profile_override: None,
        file_search,
        conversation_frame: Default::default(),
        overlay: None,
        pending_thread_switch_resets: 0,
        pending_input_drain: None,
        enhanced_keys_supported: false,
        keymap: crate::keymap::RuntimeKeymap::defaults(),
        key_chord_matcher: crate::keymap::KeyChordMatcher::default(),
        routed_key_activation: None,
        status_line_invalid_items_warned: Arc::new(AtomicBool::new(false)),
        terminal_title_invalid_items_warned: Arc::new(AtomicBool::new(false)),
        feedback: codex_feedback::CodexFeedback::new(),
        feedback_audience: FeedbackAudience::External,
        environment_manager: Arc::new(EnvironmentManager::default_for_tests()),
        app_server_target: crate::AppServerTarget::Embedded,
        app_server_backend_id: None,
        reconnect: Default::default(),
        pending_right_click_paste: None,
        right_click_paste_environment: super::right_click_paste::PasteEnvironment {
            platform_default: true,
            ssh: false,
            wsl: false,
            owner: crate::terminal_capabilities::PasteOwner::Application,
        },
        daemon_cli_executable: None,
        pending_update_action: None,
        daemon_restart: None,
        remote_control_pending: false,
        pending_shutdown_exit_thread_id: None,
        threads: Default::default(),
        background_voice: None,
        cloud_title_shutdown: Default::default(),
        backend_registry: Default::default(),
        agents_overview: Default::default(),
        saved_openings: Default::default(),
        model_preview_load: None,
        zoomed_thread: None,
        exact_sidebar_width: None,
        divider_drag: None,
        pane_resize: None,
        passive_link_drag: None,
        sidebar_press: None,
        primary_thread_id: None,
        last_subagent_backfill_attempt: None,
        dynamic_tool_status_updates: tokio::sync::broadcast::channel(/*capacity*/ 64).0,
        pending_startup_thread_start: false,
        pending_server_version_notice: None,
        pending_open_resume_picker: false,
        pending_managed_worktree_creation: false,
        pending_working_directory_change: None,
        pending_start_managed_worktree: None,
        pending_managed_worktree_created: None,
        pending_managed_worktree_transition: None,
        pending_managed_worktree_attach: None,
        startup_protected_input_boundary: false,
        startup_pending_protected_request: false,
        account_email_request_id: None,
        rate_limit_hard_stop_generation: 0,
        rate_limit_refresh_state: Default::default(),
        pending_mcp_login_start: None,
        active_mcp_login_ids: HashMap::new(),
        pending_toggles: Default::default(),
        _test_codex_home: test_codex_home,
    })
}

pub(super) async fn make_test_app_with_channels() -> (
    Box<App>,
    tokio::sync::mpsc::UnboundedReceiver<AppEvent>,
    tokio::sync::mpsc::UnboundedReceiver<Op>,
) {
    let (mut chat_widget, app_event_tx, rx, op_rx) =
        boxed_future!(make_chatwidget_manual_with_sender()).await;
    let test_codex_home = chat_widget.test_codex_home.take();
    let config = chat_widget.config_ref().clone();
    let file_search = FileSearchManager::new(config.cwd.to_path_buf(), app_event_tx.clone());
    let model = get_model_offline_for_tests(config.model.as_deref());
    let session_telemetry = test_session_telemetry(&config, model.as_str());

    (
        Box::new(App {
            statusline_picker: None,
            provider_writes: HashMap::new(),
            feature_write_lock: Arc::default(),
            config_notification_test_generation: 0,
            config_notification_test_pending: None,
            model_catalog: chat_widget.model_catalog(),
            session_telemetry,
            backend_event_generations: HashMap::new(),
            app_event_tx,
            model_offers: Default::default(),
            thread_views: ThreadViews::new(Default::default(), chat_widget),
            workspace_command_runner: None,
            backend_preference_context: backend_selection::BackendPreferenceContext::new(
                &config,
                Some(config.cwd.to_path_buf()),
            ),
            launch_cwd: config.cwd.to_path_buf(),
            runtime_working_directory_override: None,
            local_settings: crate::test_support::client_settings(&config),
            config,
            cli_kv_overrides: Vec::new(),
            harness_overrides: ConfigOverrides::default(),
            loader_overrides: LoaderOverrides::without_managed_config_for_tests(),
            cloud_config_bundle: CloudConfigBundleLoader::default(),
            runtime_approval_policy_override: None,
            runtime_approvals_reviewer_override: None,
            runtime_permission_profile_override: None,
            file_search,
            conversation_frame: Default::default(),
            overlay: None,
            pending_thread_switch_resets: 0,
            pending_input_drain: None,
            enhanced_keys_supported: false,
            keymap: crate::keymap::RuntimeKeymap::defaults(),
            key_chord_matcher: crate::keymap::KeyChordMatcher::default(),
            routed_key_activation: None,
            status_line_invalid_items_warned: Arc::new(AtomicBool::new(false)),
            terminal_title_invalid_items_warned: Arc::new(AtomicBool::new(false)),
            feedback: codex_feedback::CodexFeedback::new(),
            feedback_audience: FeedbackAudience::External,
            environment_manager: Arc::new(EnvironmentManager::default_for_tests()),
            app_server_target: crate::AppServerTarget::Embedded,
            app_server_backend_id: None,
            reconnect: Default::default(),
            pending_right_click_paste: None,
            right_click_paste_environment: super::right_click_paste::PasteEnvironment {
                platform_default: true,
                ssh: false,
                wsl: false,
                owner: crate::terminal_capabilities::PasteOwner::Application,
            },
            daemon_cli_executable: None,
            pending_update_action: None,
            daemon_restart: None,
            remote_control_pending: false,
            pending_shutdown_exit_thread_id: None,
            threads: Default::default(),
            background_voice: None,
            cloud_title_shutdown: Default::default(),
            backend_registry: Default::default(),
            agents_overview: Default::default(),
            saved_openings: Default::default(),
            model_preview_load: None,
            zoomed_thread: None,
            exact_sidebar_width: None,
            divider_drag: None,
            pane_resize: None,
            passive_link_drag: None,
            sidebar_press: None,
            primary_thread_id: None,
            last_subagent_backfill_attempt: None,
            dynamic_tool_status_updates: tokio::sync::broadcast::channel(/*capacity*/ 64).0,
            pending_startup_thread_start: false,
            pending_server_version_notice: None,
            pending_open_resume_picker: false,
            pending_managed_worktree_creation: false,
            pending_working_directory_change: None,
            pending_start_managed_worktree: None,
            pending_managed_worktree_created: None,
            pending_managed_worktree_transition: None,
            pending_managed_worktree_attach: None,
            startup_protected_input_boundary: false,
            startup_pending_protected_request: false,
            account_email_request_id: None,
            rate_limit_hard_stop_generation: 0,
            rate_limit_refresh_state: Default::default(),
            pending_mcp_login_start: None,
            active_mcp_login_ids: HashMap::new(),
            pending_toggles: Default::default(),
            _test_codex_home: test_codex_home,
        }),
        rx,
        op_rx,
    )
}

#[tokio::test]
async fn thread_goal_pause_and_resume_without_a_goal_explain_how_to_create_one() -> Result<()> {
    use codex_app_server_protocol::ThreadGoalStatus;

    let (mut app, mut events, _ops) = make_test_app_with_channels().await;
    let mut server = crate::start_embedded_app_server_for_picker(&app.config).await?;
    let thread_id = server.start_thread(&app.config).await?.session.thread_id;
    app.activate_thread_channel(thread_id).await;

    crate::chatwidget::tests::helpers::enable_traditional_goals(&mut app.chat_widget);
    for status in [ThreadGoalStatus::Paused, ThreadGoalStatus::Active] {
        app.set_thread_goal_status(&mut server, thread_id, status)
            .await;
        insta::allow_duplicates! {
            insta::assert_snapshot!(next_history_message(&mut events), @"■ No goal is set. Use `/goal <objective>` to create one.");
        }
    }
    let mut model = crate::test_support::TEST_MODEL_PRESETS[0].clone();
    model.show_in_picker = true;
    model
        .supported_reasoning_efforts
        .push(codex_protocol::openai_models::ReasoningEffortPreset {
            effort: ReasoningEffortConfig::Persistent,
            description: "Continue working".into(),
        });
    server.bootstrap(&app.config).await?;
    server.set_available_models(vec![model.clone()]);
    let mut changed = app.config.clone();
    changed.model_catalog = Some(Default::default());
    assert!(!server.persistent_available_for_new_chat(
        &changed,
        &changed.model_provider_id,
        changed.model.as_deref(),
        /*catalog*/ None,
    ));
    let migrated = server.start_thread(&app.config).await?.session.thread_id;
    server.set_available_models(Vec::new());
    app.bind_thread_view(Some(migrated));
    app.chat_widget
        .set_model(crate::model_catalog::LUNA_RESERVE_MODEL);
    app.open_thread_goal_menu(&mut server, migrated).await;
    insta::assert_snapshot!(next_history_message(&mut events), @"■ Goal tools are disabled in this chat. Use /new to start a chat with goals.");
    app.bind_thread_view(Some(thread_id));
    app.chat_widget.set_model(&model.model);
    crate::chatwidget::tests::helpers::set_test_model_catalog(&mut app.chat_widget, vec![model]);
    app.set_thread_goal_status(&mut server, thread_id, ThreadGoalStatus::Paused)
        .await;
    insta::assert_snapshot!(next_history_message(&mut events), @"■ No goal is currently set.");
    insta::assert_snapshot!(next_history_message(&mut events), @"• Use /goal to enable persistent mode, then send your task.");
    let missing = ThreadId::new();
    app.bind_thread_view(Some(missing));
    app.set_thread_goal_status(&mut server, missing, ThreadGoalStatus::Active)
        .await;
    insta::assert_snapshot!(next_history_message(&mut events), @"■ Could not check whether goals are enabled. Try again.");

    app.bind_thread_view(Some(thread_id));
    server
        .thread_goal_set(
            thread_id,
            Some("Keep this objective".into()),
            Some(ThreadGoalStatus::Paused),
            /*token_budget*/ None,
        )
        .await?;
    std::fs::write(
        app.config.codex_home.join("config.toml"),
        "[features]\ngoals = false\n",
    )?;
    app.open_thread_goal_menu(&mut server, thread_id).await;
    assert!(next_history_message(&mut events).contains("Keep this objective"));
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn set_thread_goal_draft_materializes_long_objective_and_confirms_before_paste() -> Result<()>
{
    let mut app = make_test_app().await;
    let mut app_server =
        crate::start_embedded_app_server_for_picker(app.chat_widget.config_ref()).await?;
    let started = app_server
        .start_thread(app.chat_widget.config_ref())
        .await?;
    let thread_id = started.session.thread_id;
    app.enqueue_primary_thread_session(started.session, started.turns)
        .await?;
    let long_paste = "한글".repeat(MAX_THREAD_GOAL_OBJECTIVE_CHARS / 2);
    let long_placeholder = "[Pasted Content 4000 chars]";
    let objective = format!("Prefix {long_paste} suffix");

    app.set_thread_goal_draft(
        &mut app_server,
        thread_id,
        crate::goal_files::GoalDraft {
            objective: format!("Prefix {long_placeholder} suffix"),
            text_elements: vec![TextElement::new(
                (7..7 + long_placeholder.len()).into(),
                Some(long_placeholder.to_string()),
            )],
            pending_pastes: vec![(long_placeholder.to_string(), long_paste)],
            ..Default::default()
        },
        crate::app_event::ThreadGoalSetMode::ConfirmIfExists,
    )
    .await;

    let response = app_server.thread_goal_get(thread_id).await?;
    let goal = response.goal.expect("goal should be set");
    let saved_objective = goal.objective.clone();
    let codex_home = app_server
        .codex_home_path(&app.chat_widget.config_ref().codex_home)
        .expect("codex home");
    assert!(goal_files::objective_file_path(&goal.objective, Some(&codex_home)).is_some());
    assert_eq!(
        goal_files::objective_text_for_edit(&mut app_server, Some(&codex_home), &goal.objective)
            .await
            .expect("managed goal file should be readable"),
        objective
    );
    let is_managed = |home: &AppServerPath, path: &str| {
        let reference = goal_files::objective_file_reference(&AppServerPath::from_app_server(path))
            .expect("goal objective reference");
        goal_files::objective_file_path(&reference, Some(home)).is_some()
    };
    let suffix = "attachments/00000000-0000-4000-8000-000000000000/goal-objective.md";
    for path in [
        format!("/tmp/{suffix}"),
        format!("{codex_home}/../other/{suffix}"),
        format!("{codex_home}/other/{suffix}"),
    ] {
        assert!(!is_managed(&codex_home, &path));
    }
    assert!(!is_managed(
        &AppServerPath::from_app_server("/tmp/codex\\home"),
        &format!("/tmp/codex/home/{suffix}")
    ));
    let unix_path = AppServerPath::from_app_server("/tmp/codex\\").join("a");
    assert_eq!(unix_path.as_str(), "/tmp/codex\\/a");
    let attachments_dir = app.chat_widget.config_ref().codex_home.join("attachments");
    let attachment_count = std::fs::read_dir(&attachments_dir)?.count();
    let placeholder = "[Pasted Content 5 chars]";
    let paste_draft = crate::goal_files::GoalDraft {
        objective: format!("Use {placeholder}"),
        text_elements: vec![TextElement::new(
            (4..4 + placeholder.len()).into(),
            Some(placeholder.to_string()),
        )],
        pending_pastes: vec![(placeholder.to_string(), "hello".to_string())],
        ..Default::default()
    };

    app.set_thread_goal_draft(
        &mut app_server,
        thread_id,
        paste_draft.clone(),
        crate::app_event::ThreadGoalSetMode::ConfirmIfExists,
    )
    .await;

    assert_eq!(
        std::fs::read_dir(&attachments_dir)?.count(),
        attachment_count
    );
    assert_eq!(
        app_server
            .thread_goal_get(thread_id)
            .await?
            .goal
            .expect("goal should still be set")
            .objective,
        saved_objective
    );

    app.set_thread_goal_draft(
        &mut app_server,
        thread_id,
        paste_draft,
        crate::app_event::ThreadGoalSetMode::ReplaceExisting,
    )
    .await;
    let goal = app_server
        .thread_goal_get(thread_id)
        .await?
        .goal
        .expect("replacement goal should be set");
    assert_eq!(goal.objective, "Use hello");
    assert_eq!(
        std::fs::read_dir(&attachments_dir)?.count(),
        attachment_count
    );
    app.open_thread_goal_editor(&mut app_server, Some(thread_id))
        .await;
    insta::assert_snapshot!(
        "pasted_goal_editor",
        render_bottom_popup(&app.chat_widget, /*width*/ 80)
    );

    let stale_paste = (placeholder.to_string(), "hello".to_string());
    app.set_thread_goal_draft(
        &mut app_server,
        thread_id,
        crate::goal_files::GoalDraft {
            objective: "small goal".to_string(),
            pending_pastes: vec![stale_paste],
            ..Default::default()
        },
        crate::app_event::ThreadGoalSetMode::ReplaceExisting,
    )
    .await;
    assert_eq!(
        std::fs::read_dir(&attachments_dir)?.count(),
        attachment_count
    );

    let whitespace_placeholder = "[Pasted Content 3 chars]";
    app.set_thread_goal_draft(
        &mut app_server,
        thread_id,
        crate::goal_files::GoalDraft {
            objective: whitespace_placeholder.to_string(),
            text_elements: vec![TextElement::new(
                (0..whitespace_placeholder.len()).into(),
                Some(whitespace_placeholder.to_string()),
            )],
            pending_pastes: vec![(whitespace_placeholder.to_string(), " \n\t".to_string())],
            ..Default::default()
        },
        crate::app_event::ThreadGoalSetMode::ReplaceExisting,
    )
    .await;
    assert_eq!(
        std::fs::read_dir(&attachments_dir)?.count(),
        attachment_count
    );
    assert_eq!(
        app_server
            .thread_goal_get(thread_id)
            .await?
            .goal
            .expect("small goal should remain set")
            .objective,
        "small goal"
    );

    let image_dir = tempfile::tempdir()?;
    let image_path = image_dir.path().join("local-image.png");
    std::fs::write(&image_path, b"png bytes")?;
    let image_placeholder = "[Image #3]";
    app.set_thread_goal_draft(
        &mut app_server,
        thread_id,
        crate::goal_files::GoalDraft {
            objective: format!("Describe {placeholder} {image_placeholder}"),
            text_elements: vec![
                TextElement::new(
                    (9..9 + placeholder.len()).into(),
                    Some(placeholder.to_string()),
                ),
                TextElement::new(
                    (10 + placeholder.len()..10 + placeholder.len() + image_placeholder.len())
                        .into(),
                    Some(image_placeholder.to_string()),
                ),
            ],
            pending_pastes: vec![(placeholder.to_string(), "hello".to_string())],
            local_images: vec![crate::bottom_pane::LocalImageAttachment {
                placeholder: image_placeholder.to_string(),
                path: image_path,
            }],
            remote_image_urls: vec![
                "https://example.com/first.png".into(),
                "https://example.com/second.png".into(),
            ],
        },
        crate::app_event::ThreadGoalSetMode::ReplaceExisting,
    )
    .await;
    let objective = app_server
        .thread_goal_get(thread_id)
        .await?
        .goal
        .expect("image goal should be set")
        .objective;
    let copied_image = objective
        .strip_prefix("Describe hello image file: ")
        .and_then(|text| text.split_once("\n\n"))
        .map(|(path, _)| path)
        .expect("copied image path");
    assert_eq!(std::fs::read(copied_image)?, b"png bytes");
    assert!(objective.contains(
        "Referenced image URLs:\n- [Image #1]: https://example.com/first.png\n- [Image #2]: https://example.com/second.png"
    ));
    app_server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn replace_goal_confirmation_snapshot() {
    let mut app = make_test_app().await;
    app.show_replace_thread_goal_confirmation(
        ThreadId::new(),
        goal_files::GoalDraft {
            objective: "New goal".to_string(),
            ..Default::default()
        },
    );
    assert_app_snapshot!(
        "replace_goal_confirmation",
        render_bottom_popup(&app.chat_widget, /*width*/ 80)
    );
}

pub(super) fn test_thread_session(thread_id: ThreadId, cwd: PathBuf) -> ThreadSessionState {
    ThreadSessionState {
        system1_enabled: false,
        system1_revision: 0,
        system1_error: None,
        system1_failure_episode: 0,
        agent_role: None,
        thread_source: None,
        read_only_history: false,
        thread_settings_confirmed: true,
        confirmed_permissions: None,
        default_environment_cwd: None,
        daybreak_enabled: false,
        environment_host: crate::thread_environment_host::ThreadEnvironmentHost::Local,
        thread_id,
        forked_from_id: None,
        fork_parent_title: None,
        thread_name: None,
        model: "gpt-test".to_string(),
        model_provider_id: "openai".to_string(),
        service_tier: None,
        approval_policy: AskForApproval::Never,
        approvals_reviewer: ApprovalsReviewer::User,
        permission_profile: PermissionProfile::read_only(),
        active_permission_profile: None,
        cwd: cwd.abs().into(),
        runtime_workspace_roots: Vec::new(),
        instruction_source_paths: Vec::new(),
        reasoning_effort: None,
        collaboration_mode: None,
        message_history: None,
        network_proxy: None,
        rollout_path: Some(PathBuf::new()),
    }
}

fn plain_line_cell(text: impl Into<String>) -> Arc<dyn HistoryCell> {
    Arc::new(PlainHistoryCell::new(vec![Line::from(text.into())])) as Arc<dyn HistoryCell>
}

#[tokio::test]
async fn owned_stream_reflows_at_allocated_width_without_reporting_activity() -> Result<()> {
    let table = "| Left | Right |\n| --- | --- |\n| one two three four five six seven | red blue green white orange |\n";
    for kind in ["answer", "plan"] {
        let mut app = make_test_app().await;
        let id = ThreadId::new();
        super::owned_transcript::tests::attach_thread(&mut app, id);
        app.transcript_cells = (0..40)
            .map(|i| plain_line_cell(format!("history-{i}")))
            .collect();
        if kind == "plan" {
            app.chat_widget
                .set_feature_enabled(Feature::CollaborationModes, /*enabled*/ true);
            app.thread_views
                .current_mut()
                .chat_widget
                .set_collaboration_mask(
                    crate::collaboration_modes::plan_mask(&app.model_catalog).unwrap(),
                );
        }
        let delta = |text: &str| match kind {
            "plan" => {
                ServerNotification::PlanDelta(codex_app_server_protocol::PlanDeltaNotification {
                    thread_id: id.to_string(),
                    turn_id: kind.into(),
                    item_id: kind.into(),
                    delta: text.into(),
                })
            }
            _ => agent_message_delta_notification(id, kind, kind, text),
        };
        let mut tui = crate::tui::test_support::make_test_tui()?;
        tui.set_owned_screen(/*owned*/ true)?;
        let mut draw = |app: &mut App, width| -> Result<String> {
            let screen = tui.terminal.last_known_screen_size;
            app.handle_draw_pre_render(&mut tui, screen)?;
            let frames = tui.frame_requester();
            let mut painted = Default::default();
            tui.draw(screen.height, |frame| {
                let area = Rect {
                    width,
                    ..frame.area()
                };
                let prepared = app.prepare_conversation(frame.area(), Some(area), &frames);
                painted = app.paint_conversation(frame, &prepared);
            })?;
            app.finish_conversation(&mut tui, painted)?;
            Ok(super::owned_transcript::tests::buffer_text(
                tui.terminal.previous_buffer(),
            ))
        };
        app.chat_widget
            .handle_server_notification(delta(table), /*replay_kind*/ None);
        app.local_settings.tui.max_conversation_width = Some(64);
        for (available, width) in [(80_u16, 64_u16), (44, 44), (70, 64)] {
            let frame = draw(&mut app, available)?;
            let mut expected = Vec::new();
            let reserved = if kind == "plan" { 4 } else { 2 };
            crate::markdown::append_markdown_agent(
                table,
                Some(usize::from(width) - reserved),
                &mut expected,
            );
            let separator = expected
                .iter()
                .map(ToString::to_string)
                .find(|line| line.contains('━'))
                .unwrap();
            assert!(
                frame.lines().any(|line| line.trim() == separator.trim()),
                "{kind} at {width}: {frame}"
            );
            if kind == "answer" && width == 44 {
                insta::assert_snapshot!(
                    "allocated_stream_table",
                    normalize_snapshot_paths(frame.as_str())
                );
            }
        }
        app.jump_to_transcript_entry(/*index*/ 8);
        for width in [80, 44, 80] {
            let held = draw(&mut app, width)?;
            assert!(
                held.contains("history-8")
                    && held.contains("Back to bottom")
                    && !held.contains("New activity"),
                "{kind}: {held}"
            );
        }
        // Deliver output without painting it. The next resize must preserve that unseen revision.
        app.chat_widget.handle_server_notification(
            delta("| new row | arrived |\n"),
            /*replay_kind*/ None,
        );
        let changed = draw(&mut app, 44)?;
        assert!(
            changed.contains("history-8") && changed.contains("New activity"),
            "{kind}: {changed}"
        );
        app.transcript_view.jump_to_latest();
        assert_eq!(draw(&mut app, 80)?.matches("new row").count(), 1, "{kind}");
    }
    Ok(())
}

#[tokio::test]
async fn app_server_thread_replacement_clears_previous_transcript_before_replay() -> Result<()> {
    let (mut app, mut events, _op_rx) = make_test_app_with_channels().await;
    app.local_settings.tui.show_tooltips = false;
    let previous_thread_id = ThreadId::new();
    app.enqueue_primary_thread_session(
        test_thread_session(previous_thread_id, test_path_buf("/tmp/previous")),
        Vec::new(),
    )
    .await?;
    while events.try_recv().is_ok() {}
    app.transcript_cells = vec![plain_line_cell("Previous thread transcript")];
    app.deferred_history_lines = vec![Line::from("Previous pending history").into()];
    let mut app_server = crate::start_embedded_app_server_for_picker(&app.config).await?;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    tui.insert_history_lines(vec![Line::from("Previous pending history")]);
    app.chat_widget
        .add_plain_history_lines(vec![Line::from("Previous queued history")]);
    app.open_transcript_overlay(&mut tui);
    assert!(tui.is_alt_screen_active());

    let next_thread_id = ThreadId::new();
    app.replace_chat_widget_with_app_server_thread(
        &mut tui,
        &mut app_server,
        AppServerStartedThread {
            session: test_thread_session(next_thread_id, test_path_buf("/tmp/next")),
            turns: vec![test_turn(
                "next-turn",
                TurnStatus::Completed,
                vec![ThreadItemPayload::UserMessage {
                    id: "next-user".to_string(),
                    client_id: None,
                    content: vec![AppServerUserInput::Text {
                        text: "Next thread prompt".to_string(),
                        text_elements: Vec::new(),
                    }],
                }],
            )],
            blocks_direct_input: false,
            task_tools_available: false,
        },
        session_lifecycle::ThreadAttachPresentation::SessionLineage,
        /*initial_user_message*/ None,
    )
    .await?;

    assert_eq!(app.chat_widget.thread_id(), Some(next_thread_id));
    assert!(!tui.is_alt_screen_active());
    assert!(app.transcript_cells.is_empty());
    assert!(app.deferred_history_lines.is_empty());
    // The reset must still run if the transport disconnects before queued events are handled.
    app.reconnect.offline = true;
    while let Ok(event) = events.try_recv() {
        app.handle_event(&mut tui, &mut app_server, event).await?;
    }
    let replayed_prompts = app
        .transcript_cells
        .iter()
        .filter_map(|cell| {
            cell.as_any()
                .downcast_ref::<UserHistoryCell>()
                .map(|user| user.message.as_str())
        })
        .collect::<Vec<_>>();
    assert_snapshot!(replayed_prompts.join("\n"), @"Next thread prompt");
    assert!(app.transcript_cells.iter().all(|cell| {
        !lines_to_single_string(&cell.display_lines(/*width*/ 80))
            .contains("Previous queued history")
    }));
    let rendered = app
        .render_transcript_lines_for_reflow(/*width*/ 80)
        .lines
        .iter()
        .map(|line| {
            let text = rendered_line_text(line);
            if text.trim() == test_path_buf("/tmp/next").display().to_string() {
                "     <thread cwd>".to_string()
            } else {
                text
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(!rendered.contains("Previous thread transcript"));
    assert!(!rendered.contains("Previous queued history"));
    assert_snapshot!(rendered.replace(CODEX_CLI_VERSION, "<VERSION>"));
    app_server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn snapshot_thread_switch_discards_queued_previous_history() -> Result<()> {
    let (mut app, mut events, _op_rx) = make_test_app_with_channels().await;
    app.transcript_cells = vec![plain_line_cell("Previous thread transcript")];
    app.chat_widget
        .add_plain_history_lines(vec![Line::from("Previous queued history")]);
    let mut tui = crate::tui::test_support::make_test_tui()?;
    let mut app_server = crate::start_embedded_app_server_for_picker(&app.config).await?;
    let next_thread_id = ThreadId::new();
    app.render_thread_snapshot(
        &mut tui,
        &mut app_server,
        next_thread_id,
        ThreadEventSnapshot {
            output_tps: None,
            inferred_session: false,
            delegated_turns: Vec::new(),
            session: Some(test_thread_session(
                next_thread_id,
                test_path_buf("/tmp/next"),
            )),
            turns: vec![test_turn(
                "next-turn",
                TurnStatus::Completed,
                vec![ThreadItemPayload::UserMessage {
                    id: "next-user".to_string(),
                    client_id: None,
                    content: vec![AppServerUserInput::Text {
                        text: "Next thread prompt".to_string(),
                        text_elements: Vec::new(),
                    }],
                }],
            )],
            events: Vec::new(),
            active_reasoning_item: None,
            reasoning_state: Default::default(),
            latest_turn_id: None,
            input_state: None,
        },
        /*selection*/ None,
    )
    .await?;
    assert_eq!(app.pending_thread_switch_resets, 1);
    while let Ok(event) = events.try_recv() {
        app.handle_event(&mut tui, &mut app_server, event).await?;
    }
    assert_eq!(app.pending_thread_switch_resets, 0);
    let rendered = app
        .render_transcript_lines_for_reflow(/*width*/ 80)
        .lines
        .iter()
        .map(rendered_line_text)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(!rendered.contains("Previous thread transcript"));
    assert!(!rendered.contains("Previous queued history"));
    assert!(rendered.contains("Next thread prompt"));
    app_server.shutdown().await?;
    Ok(())
}

fn rendered_line_text(line: &crate::terminal_hyperlinks::HyperlinkLine) -> String {
    line.line
        .spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect()
}

#[tokio::test]
async fn capped_resize_reflow_renders_recent_suffix_only() {
    let (mut app, _rx, _op_rx) = make_test_app_with_channels().await;
    app.local_settings.tui.terminal_resize_reflow_max_rows = Some(5);
    app.transcript_cells = (0..20)
        .map(|i| plain_line_cell(format!("cell {i}")))
        .collect();

    let rendered = app.render_transcript_lines_for_reflow(/*width*/ 80);

    assert_eq!(rendered.lines.len(), 5);
    assert_eq!(
        rendered
            .lines
            .iter()
            .map(rendered_line_text)
            .collect::<Vec<_>>(),
        vec![
            "Earlier messages are available — press ⌃t to view the full transcript".to_string(),
            String::new(),
            "cell 18".to_string(),
            String::new(),
            "cell 19".to_string(),
        ]
    );
}

#[tokio::test]
async fn uncapped_resize_reflow_renders_all_cells_when_row_cap_absent() {
    let (mut app, _rx, _op_rx) = make_test_app_with_channels().await;
    app.local_settings.tui.terminal_resize_reflow_max_rows = Some(0);
    app.transcript_cells = (0..20)
        .map(|i| plain_line_cell(format!("cell {i}")))
        .collect();

    let rendered = app.render_transcript_lines_for_reflow(/*width*/ 80);

    assert_eq!(rendered.lines.len(), 39);
    assert_eq!(rendered_line_text(&rendered.lines[0]), "cell 0");
    assert_eq!(rendered_line_text(&rendered.lines[38]), "cell 19");
}

#[tokio::test]
async fn closing_fullscreen_inline_overlay_restores_history_once() -> Result<()> {
    let (mut app, _rx, _op_rx) = make_test_app_with_channels().await;
    app.transcript_cells = vec![plain_line_cell("Previous conversation")];
    let mut tui = crate::tui::test_support::make_test_tui()?;
    tui.set_alt_screen_enabled(/*enabled*/ false);
    let screen_size = tui.terminal.last_known_screen_size;
    tui.insert_history_lines(vec![Line::from("Previous conversation")]);
    app.render_chat_widget_frame(&mut tui, screen_size)?;

    // Content-height popups keep the existing history without rebuilding scrollback.
    let popup_height = screen_size.height - 1;
    tui.draw(popup_height, |_| {})?;
    app.render_chat_widget_frame(&mut tui, screen_size)?;
    assert!(!app.has_emitted_history_lines);

    tui.enter_alt_screen()?;
    tui.draw(screen_size.height, |_| {})?;
    tui.leave_alt_screen()?;
    app.render_chat_widget_frame(&mut tui, screen_size)?;

    assert!(tui.terminal.viewport_area.height < screen_size.height);
    assert!(tui.terminal.viewport_area.y > 0);
    assert!(app.has_emitted_history_lines);

    let deferred = vec![Line::from("Pending history").into()];
    app.deferred_history_lines = deferred.clone();
    app.render_chat_widget_frame(&mut tui, screen_size)?;
    assert_eq!(app.deferred_history_lines, deferred);
    Ok(())
}

#[tokio::test]
async fn copy_picker_opening_preserves_terminal_scrollback_without_reflow() {
    let (mut app, mut app_event_rx, _op_rx) = make_test_app_with_channels().await;
    app.chat_widget.local_settings.transcript_mode =
        crate::transcript_mode::TranscriptMode::Terminal;
    let response = "Existing response\n\n```rust\nkeep_scrollback();\n```";
    app.chat_widget.handle_server_notification(
        ServerNotification::ItemCompleted(
            codex_app_server_protocol::ItemCompletedNotification::new(
                String::new(),
                "turn-1".to_string(),
                serde_json::from_value(serde_json::json!({
                    "type": "agentMessage",
                    "id": "message-1",
                    "text": response,
                }))
                .expect("valid completed agent message"),
                /*started_at_ms*/ None,
                /*completed_at_ms*/ 0,
            ),
        ),
        /*replay_kind*/ None,
    );
    while app_event_rx.try_recv().is_ok() {}

    app.transcript_cells = vec![
        plain_line_cell("Older terminal scrollback"),
        Arc::new(AgentMarkdownCell::new(
            response.to_string(),
            Path::new("/tmp"),
        )),
    ];
    app.deferred_history_lines = vec![Line::from("Buffered scrollback").into()];
    app.has_emitted_history_lines = true;
    app.scrollback_has_older_history = true;
    app.transcript_reflow.note_width(/*width*/ 80);
    let before = app
        .render_transcript_lines_for_reflow(/*width*/ 80)
        .lines
        .iter()
        .map(rendered_line_text)
        .collect::<Vec<_>>();

    app.chat_widget.apply_external_edit("/copy".to_string());
    assert!(!render_bottom_popup(&app.chat_widget, /*width*/ 80).contains("Whole response"));
    app.chat_widget
        .handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));

    assert!(render_bottom_popup(&app.chat_widget, /*width*/ 80).contains("Whole response"));
    assert_eq!(
        app.render_transcript_lines_for_reflow(/*width*/ 80)
            .lines
            .iter()
            .map(rendered_line_text)
            .collect::<Vec<_>>(),
        before
    );
    assert_eq!(app.transcript_cells.len(), 2);
    assert_eq!(app.deferred_history_lines.len(), 1);
    assert!(app.has_emitted_history_lines);
    assert!(app.scrollback_has_older_history);
    assert!(!app.transcript_reflow.has_pending_reflow());
    while let Ok(event) = app_event_rx.try_recv() {
        assert!(
            !matches!(
                event,
                AppEvent::ClearUi { .. }
                    | AppEvent::ImplementPlanInFreshSession { .. }
                    | AppEvent::InsertHistoryCell(_)
                    | AppEvent::ConsolidateAgentMessage { .. }
            ),
            "opening a picker must not modify terminal scrollback: {event:?}"
        );
    }
}

#[tokio::test]
async fn uncapped_resize_reflow_renders_all_cells_under_row_limit() {
    let (mut app, _rx, _op_rx) = make_test_app_with_channels().await;
    app.local_settings.tui.terminal_resize_reflow_max_rows = Some(100);
    app.transcript_cells = (0..3)
        .map(|i| plain_line_cell(format!("cell {i}")))
        .collect();

    let rendered = app.render_transcript_lines_for_reflow(/*width*/ 80);

    assert_eq!(
        rendered
            .lines
            .iter()
            .map(rendered_line_text)
            .collect::<Vec<_>>(),
        vec![
            "cell 0".to_string(),
            String::new(),
            "cell 1".to_string(),
            String::new(),
            "cell 2".to_string(),
        ]
    );
}

#[tokio::test]
async fn initial_replay_buffer_keeps_recent_rows_when_row_cap_present() {
    let (mut app, _rx, _op_rx) = make_test_app_with_channels().await;
    app.local_settings.tui.terminal_resize_reflow_max_rows = Some(3);

    app.begin_initial_history_replay_buffer();
    for index in 0..5 {
        App::buffer_initial_history_replay_display_lines(
            app.initial_history_replay_buffer
                .as_mut()
                .expect("initial replay buffer active"),
            vec![Line::from(format!("line {index}")).into()],
            /*max_rows*/ 3,
        );
    }

    let buffer = app
        .initial_history_replay_buffer
        .as_ref()
        .expect("initial replay buffer should remain active");
    assert_eq!(
        buffer
            .retained_lines
            .iter()
            .map(rendered_line_text)
            .collect::<Vec<_>>(),
        vec![
            "line 2".to_string(),
            "line 3".to_string(),
            "line 4".to_string(),
        ]
    );
}

#[tokio::test]
async fn required_stream_reflow_during_capped_initial_replay_uses_transcript_tail() -> Result<()> {
    let (mut app, _rx, _op_rx) = make_test_app_with_channels().await;
    app.local_settings.tui.terminal_resize_reflow_max_rows = Some(20);
    app.transcript_cells = vec![
        plain_line_cell("latest user question"),
        Arc::new(AgentMarkdownCell::new(
            "Final answer:\n\n| Pattern | Outcome |\n| --- | --- |\n| Table tail | Preserved |"
                .to_string(),
            Path::new("/tmp"),
        )),
    ];

    app.begin_initial_history_replay_buffer();
    App::buffer_initial_history_replay_display_lines(
        app.initial_history_replay_buffer
            .as_mut()
            .expect("initial replay buffer active"),
        vec![Line::from("latest user question").into()],
        /*max_rows*/ 20,
    );

    let mut tui = crate::tui::test_support::make_test_tui()?;
    app.finish_required_stream_reflow(&mut tui)?;

    let buffer = app
        .initial_history_replay_buffer
        .as_ref()
        .expect("initial replay buffer should remain active");
    assert_eq!(
        (
            buffer.retained_lines.len(),
            buffer.render_from_transcript_tail
        ),
        (0, true),
    );

    let rendered = app.render_transcript_lines_for_reflow(/*width*/ 80);
    assert_snapshot!(
        "required_stream_reflow_during_capped_initial_replay",
        rendered
            .lines
            .iter()
            .map(rendered_line_text)
            .collect::<Vec<_>>()
            .join("\n")
    );

    app.finish_initial_history_replay_buffer(&mut tui);
    assert!(app.initial_history_replay_buffer.is_none());
    assert!(app.transcript_reflow.has_pending_reflow());
    Ok(())
}

#[tokio::test]
async fn directive_only_completion_removes_streamed_directive() -> Result<()> {
    let (mut app, _rx, _op_rx) = make_test_app_with_channels().await;
    app.local_settings.tui.terminal_resize_reflow_max_rows = Some(20);
    app.begin_initial_history_replay_buffer();
    app.transcript_cells = vec![
        plain_line_cell("before directive"),
        Arc::new(AgentMessageCell::new(
            vec![Line::from(r#"::git-stage{cwd="/tmp"}"#)],
            /*is_first_line*/ true,
        )),
    ];

    let mut tui = crate::tui::test_support::make_test_tui()?;
    app.handle_consolidate_agent_message(
        &mut tui,
        AgentMarkdownCell::new(String::new(), Path::new("/tmp")),
        /*emitted_cells*/ 1,
        ConsolidationScrollbackReflow::Required,
        /*deferred_history_cell*/ None,
    )?;

    let rendered = app.render_transcript_lines_for_reflow(/*width*/ 80);
    assert_snapshot!(
        "directive_only_completion_removes_streamed_directive",
        rendered
            .lines
            .iter()
            .map(rendered_line_text)
            .collect::<Vec<_>>()
            .join("\n")
    );
    Ok(())
}

#[tokio::test]
async fn required_stream_reflow_during_capped_initial_replay_survives_transcript_overlay()
-> Result<()> {
    let (mut app, _rx, _op_rx) = make_test_app_with_channels().await;
    app.local_settings.tui.terminal_resize_reflow_max_rows = Some(7);
    app.transcript_cells = vec![
        plain_line_cell("latest user question"),
        Arc::new(AgentMessageCell::new(
            vec![Line::from("stale streamed table tail")],
            /*is_first_line*/ true,
        )),
    ];

    app.begin_initial_history_replay_buffer();
    App::buffer_initial_history_replay_display_lines(
        app.initial_history_replay_buffer
            .as_mut()
            .expect("initial replay buffer active"),
        vec![Line::from("stale streamed table tail").into()],
        /*max_rows*/ 7,
    );

    let mut tui = crate::tui::test_support::make_test_tui()?;
    app.handle_consolidate_agent_message(
        &mut tui,
        AgentMarkdownCell::new(
            "Final answer:\n\n| Pattern | Outcome |\n| --- | --- |\n| Table tail | Preserved |"
                .into(),
            Path::new("/tmp"),
        ),
        /*emitted_cells*/ 1,
        ConsolidationScrollbackReflow::Required,
        /*deferred_history_cell*/ None,
    )?;
    app.open_transcript_overlay(&mut tui);
    assert!(tui.is_alt_screen_active());

    app.finish_initial_history_replay_buffer(&mut tui);
    assert!(app.initial_history_replay_buffer.is_none());
    assert!(app.transcript_reflow.has_pending_reflow());

    let screen_size = tui.terminal.last_known_screen_size;
    app.maybe_run_resize_reflow(&mut tui, screen_size)?;
    assert!(app.transcript_reflow.has_pending_reflow());

    app.close_transcript_overlay(&mut tui);
    assert!(!tui.is_alt_screen_active());
    assert!(app.transcript_reflow.has_pending_reflow());

    let rendered = app.render_transcript_lines_for_reflow(/*width*/ 80);
    assert_eq!(rendered.lines.len(), 7);
    let rendered = rendered
        .lines
        .iter()
        .map(rendered_line_text)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(rendered.contains("Table tail"));
    assert!(rendered.contains("Preserved"));
    assert!(!rendered.contains("stale streamed table tail"));
    Ok(())
}

#[tokio::test]
async fn thread_switch_replay_buffer_uses_transcript_tail_mode_when_row_cap_present() {
    let (mut app, _rx, _op_rx) = make_test_app_with_channels().await;
    app.local_settings.tui.terminal_resize_reflow_max_rows = Some(3);

    app.begin_thread_switch_history_replay_buffer();

    let buffer = app
        .initial_history_replay_buffer
        .as_ref()
        .expect("thread switch replay buffer should be active");
    assert!(buffer.render_from_transcript_tail);
    assert!(buffer.retained_lines.is_empty());
}

#[tokio::test]
async fn thread_switch_replay_buffer_is_disabled_without_row_cap() {
    let (mut app, _rx, _op_rx) = make_test_app_with_channels().await;
    app.local_settings.tui.terminal_resize_reflow_max_rows = Some(0);

    app.begin_thread_switch_history_replay_buffer();

    assert!(app.initial_history_replay_buffer.is_none());
}

#[tokio::test]
async fn height_shrink_schedules_resize_reflow() {
    let (mut app, _rx, _op_rx) = make_test_app_with_channels().await;
    let frame_requester = crate::tui::FrameRequester::test_dummy();

    assert!(!app.handle_draw_size_change(
        ratatui::layout::Size::new(/*width*/ 118, /*height*/ 35),
        ratatui::layout::Size::new(/*width*/ 118, /*height*/ 35),
        &frame_requester,
    ));

    assert!(app.handle_draw_size_change(
        ratatui::layout::Size::new(/*width*/ 118, /*height*/ 24),
        ratatui::layout::Size::new(/*width*/ 118, /*height*/ 35),
        &frame_requester,
    ));
    assert!(app.transcript_reflow.has_pending_reflow());
}

#[tokio::test]
async fn resizing_empty_transcript_schedules_settled_size_recheck() {
    let (mut app, _rx, _op_rx) = make_test_app_with_channels().await;
    let mut tui = crate::tui::test_support::make_test_tui().expect("test tui");
    let frame_requester = crate::tui::FrameRequester::test_dummy();
    let initial_size = ratatui::layout::Size::new(/*width*/ 80, /*height*/ 24);
    let resized_size = ratatui::layout::Size::new(/*width*/ 100, /*height*/ 24);

    assert!(!app.handle_draw_size_change(initial_size, initial_size, &frame_requester));
    tui.screen_size_for_event(&TuiEvent::Resize(resized_size))
        .expect("resolve resize event");
    tui.terminal.resize(resized_size).expect("apply event size");
    assert!(app.handle_draw_size_change(resized_size, initial_size, &frame_requester));
    tokio::time::sleep(crate::transcript_reflow::TRANSCRIPT_REFLOW_DEBOUNCE).await;
    assert_eq!(
        tui.screen_size_for_event(&TuiEvent::Draw)
            .expect("resolve settled size"),
        initial_size
    );
}

pub(super) fn test_turn(turn_id: &str, status: TurnStatus, items: Vec<ThreadItemPayload>) -> Turn {
    Turn {
        id: turn_id.to_string(),
        client_turn_id: None,
        root_turn_id: None,
        items_view: codex_app_server_protocol::TurnItemsView::Full,
        token_usage: None,
        items: items.into_iter().map(ThreadItem::untimed).collect(),
        status,
        error: None,
        started_at: None,
        completed_at: None,
        duration_ms: None,
    }
}

pub(super) fn turn_started_notification(thread_id: ThreadId, turn_id: &str) -> ServerNotification {
    ServerNotification::TurnStarted(TurnStartedNotification {
        thread_id: thread_id.to_string(),
        turn: Turn {
            started_at: Some(0),
            ..test_turn(turn_id, TurnStatus::InProgress, Vec::new())
        },
    })
}

fn turn_completed_notification(
    thread_id: ThreadId,
    turn_id: &str,
    status: TurnStatus,
) -> ServerNotification {
    ServerNotification::TurnCompleted(TurnCompletedNotification {
        thread_id: thread_id.to_string(),
        turn: Turn {
            completed_at: Some(0),
            duration_ms: Some(1),
            ..test_turn(turn_id, status, Vec::new())
        },
    })
}

fn thread_closed_notification(thread_id: ThreadId) -> ServerNotification {
    ServerNotification::ThreadClosed(ThreadClosedNotification {
        thread_id: thread_id.to_string(),
    })
}

fn token_usage_notification(
    thread_id: ThreadId,
    turn_id: &str,
    model_context_window: Option<i64>,
) -> ServerNotification {
    ServerNotification::ThreadTokenUsageUpdated(ThreadTokenUsageUpdatedNotification {
        output_tokens_per_second: None,
        thread_id: thread_id.to_string(),
        turn_id: turn_id.to_string(),
        token_usage: ThreadTokenUsage {
            total: TokenUsageBreakdown {
                total_tokens: 10,
                input_tokens: 4,
                cached_input_tokens: 1,
                cache_write_input_tokens: 0,
                output_tokens: 5,
                reasoning_output_tokens: 0,
            },
            last: TokenUsageBreakdown {
                total_tokens: 10,
                input_tokens: 4,
                cached_input_tokens: 1,
                cache_write_input_tokens: 0,
                output_tokens: 5,
                reasoning_output_tokens: 0,
            },
            model_context_window,
        },
    })
}

fn agent_message_delta_notification(
    thread_id: ThreadId,
    turn_id: &str,
    item_id: &str,
    delta: &str,
) -> ServerNotification {
    ServerNotification::AgentMessageDelta(AgentMessageDeltaNotification {
        thread_id: thread_id.to_string(),
        turn_id: turn_id.to_string(),
        item_id: item_id.to_string(),
        delta: delta.to_string(),
        delta_encoded: None,
    })
}

pub(super) fn request_user_input_request(
    thread_id: ThreadId,
    turn_id: &str,
    item_id: &str,
) -> ServerRequest {
    ServerRequest::ToolRequestUserInput {
        request_id: AppServerRequestId::Integer(2),
        params: ToolRequestUserInputParams {
            thread_id: thread_id.to_string(),
            turn_id: turn_id.to_string(),
            item_id: item_id.to_string(),
            questions: Vec::new(),
            is_blocking: true,
            auto_resolution_ms: None,
        },
    }
}

#[tokio::test]
async fn feedback_submission_stages_logs_cleans_up_and_emits_error_history_cell() -> Result<()> {
    use base64::Engine;
    use base64::engine::general_purpose::STANDARD;
    use std::io::Write;
    use tracing_subscriber::fmt::writer::MakeWriter;

    let (mut app, mut app_event_rx, _op_rx) = make_test_app_with_channels().await;
    let (server, requests, proxy) =
        session_lifecycle_requests::start_recording_remote_app_server(&app.config).await?;
    let diagnostic = "SQLITE LOG WRITE FAILURE: disk full\n";
    let expected_logs = format!("{}{diagnostic}", "x".repeat(1024 * 1024 - diagnostic.len()));
    let mut writer = app.feedback.make_writer().make_writer();
    writer.write_all(&vec![b'x'; 1024 * 1024])?;
    writer.write_all(diagnostic.as_bytes())?;
    for (include_logs, staging_fails) in [(true, false), (false, false), (true, true)] {
        let home = tempdir()?;
        let tmp = home.path().join("tmp");
        if staging_fails {
            std::fs::write(&tmp, "not a directory")?;
        }
        let mut params = background_requests::build_feedback_params(
            /*origin_thread_id*/ None,
            Some(PathBuf::from("existing-rollout.jsonl")),
            FeedbackCategory::Bug,
            /*reason*/ None,
            /*turn_id*/ None,
            include_logs,
            crate::app_event::FeedbackDestination::OpenAi,
        );
        // Reject before network upload, after the client has staged its diagnostics.
        params.thread_id = Some("invalid-thread-id".into());
        let error = feedback_upload::deliver_feedback(
            server.request_handle(),
            Some(AppServerPath::from_app_server(
                home.path().display().to_string(),
            )),
            params,
            app.feedback.clone(),
            crate::app_event::FeedbackDestination::OpenAi,
        )
        .await
        .unwrap_err();
        assert!(format!("{error:#}").contains("invalid thread id"));
        let writes = session_lifecycle_requests::recorded_params(&requests, "fs/writeFile");
        let recorded = std::mem::take(&mut *requests.lock().unwrap());
        let upload = recorded
            .iter()
            .find(|r| r.method == "feedback/upload")
            .unwrap();
        let upload: FeedbackUploadParams = serde_json::from_value(upload.params.clone().unwrap())?;
        if include_logs && !staging_fails {
            assert_eq!(writes.len(), 1);
            let data = STANDARD.decode(writes[0]["dataBase64"].as_str().unwrap())?;
            assert_eq!(data, expected_logs.as_bytes());
            let path = writes[0]["path"].as_str().unwrap();
            assert_eq!(
                upload.extra_log_files,
                Some(vec![PathBuf::from("existing-rollout.jsonl"), path.into()])
            );
            assert_eq!(std::fs::read_dir(&tmp)?.count(), 0);
        } else if staging_fails {
            assert_eq!(
                upload.extra_log_files,
                Some(vec![PathBuf::from("existing-rollout.jsonl")])
            );
            assert!(
                upload
                    .reason
                    .unwrap()
                    .contains("TUI client logs were omitted")
            );
        } else {
            assert_eq!(recorded.len(), 1);
            assert_eq!(upload.extra_log_files, None);
            assert!(!tmp.exists());
        }
    }
    server.shutdown().await?;
    proxy.await??;

    app.handle_feedback_submitted(
        /*origin_thread_id*/ None,
        FeedbackCategory::Bug,
        /*include_logs*/ true,
        Err("Failed to upload feedback: boom".to_string()),
    )
    .await;

    assert_eq!(
        next_history_message(&mut app_event_rx),
        "■ Failed to upload feedback: boom"
    );
    Ok(())
}

#[tokio::test]
async fn local_feedback_saves_a_zip_with_only_consented_logs_and_never_uploads() -> Result<()> {
    use crate::app_event::FeedbackDestination;
    use crate::app_event::FeedbackReceipt;

    let (mut app, mut events, _op_rx) = make_test_app_with_channels().await;
    let (server, requests, proxy) =
        session_lifecycle_requests::start_recording_remote_app_server(&app.config).await?;
    // A queued local save must also respect the connection active at dispatch.
    app.submit_feedback(
        &server,
        FeedbackCategory::Bug,
        /*reason*/ None,
        /*turn_id*/ None,
        /*include_logs*/ true,
        FeedbackDestination::LocalZip,
    );
    assert!(next_history_message(&mut events).contains("requires a local app server"));

    let home = tempdir()?;
    let save = |directory: &std::path::Path, include_logs| {
        let params = background_requests::build_feedback_params(
            /*origin_thread_id*/ None,
            Some(directory.join("rollout-not-yet-created.jsonl")),
            FeedbackCategory::Bug,
            Some("Review before sharing".into()),
            /*turn_id*/ None,
            include_logs,
            FeedbackDestination::LocalZip,
        );
        feedback_upload::deliver_feedback(
            server.request_handle(),
            Some(AppServerPath::from_app_server(
                directory.display().to_string(),
            )),
            params,
            app.feedback.clone(),
            FeedbackDestination::LocalZip,
        )
    };
    for include_logs in [true, false] {
        let receipt = save(home.path(), include_logs).await?;
        let FeedbackReceipt::Saved { path } = receipt else {
            panic!("expected a saved ZIP");
        };
        let path = PathBuf::from(path);
        assert_eq!(path.parent(), Some(home.path().join("feedback").as_path()));
        assert_eq!(path.extension().and_then(|ext| ext.to_str()), Some("zip"));
        let name = path.file_stem().unwrap().to_str().unwrap();
        let (timestamp, suffix) = name
            .strip_prefix("codex-diagnostics-")
            .unwrap()
            .rsplit_once('-')
            .unwrap();
        chrono::NaiveDateTime::parse_from_str(timestamp, "%Y-%m-%dT%H-%M-%SZ")?;
        assert_eq!(suffix.len(), 8);
        u32::from_str_radix(suffix, 16)?;
        assert!(std::fs::read(&path)?.starts_with(b"PK"));
        let recorded = std::mem::take(&mut *requests.lock().unwrap());
        let save = recorded
            .iter()
            .find(|r| r.method == "feedback/save")
            .unwrap();
        let save: codex_app_server_protocol::FeedbackSaveParams =
            serde_json::from_value(save.params.clone().unwrap())?;
        assert_eq!(save.feedback.include_logs, include_logs);
        assert_eq!(
            recorded.iter().any(|r| r.method == "fs/writeFile"),
            include_logs
        );
        assert!(!recorded.iter().any(|r| r.method == "feedback/upload"));
    }
    // A destination this server cannot write must never turn into an upload.
    let invalid_home = home.path().join("plain-file");
    std::fs::write(&invalid_home, "not a directory")?;
    let error = save(&invalid_home, /*include_logs*/ false)
        .await
        .unwrap_err();
    let message = format!("{error:#}");
    assert!(
        message.starts_with("Failed to save feedback ZIP: Could not create the feedback directory")
    );
    assert!(message.contains("fs/createDirectory"));
    let recorded = std::mem::take(&mut *requests.lock().unwrap());
    assert!(!recorded.iter().any(|r| r.method == "feedback/upload"));
    server.shutdown().await?;
    proxy.await??;
    Ok(())
}

#[tokio::test]
async fn feedback_saved_receipt_shows_the_full_archive_path() {
    let (mut app, mut events, _op_rx) = make_test_app_with_channels().await;
    app.handle_feedback_submitted(
        /*origin_thread_id*/ None,
        FeedbackCategory::Bug,
        /*include_logs*/ false,
        Ok(crate::app_event::FeedbackReceipt::Saved {
            path: "/home/dev/.codex/feedback/codex-diagnostics-2026-11-09T23-53-00Z-a1b2c3d4.zip"
                .into(),
        }),
    )
    .await;
    insta::assert_snapshot!("feedback_saved_receipt", next_history_message(&mut events));
}

#[tokio::test]
async fn feedback_submission_for_inactive_thread_replays_into_origin_thread() {
    let (mut app, mut app_event_rx, _op_rx) = make_test_app_with_channels().await;
    let origin_thread_id = ThreadId::new();
    let active_thread_id = ThreadId::new();
    let origin_session = test_thread_session(origin_thread_id, test_path_buf("/tmp/origin"));
    let active_session = test_thread_session(active_thread_id, test_path_buf("/tmp/active"));
    app.threads.thread_event_channels.insert(
        origin_thread_id,
        ThreadEventChannel::new_with_session(
            THREAD_EVENT_CHANNEL_CAPACITY,
            origin_session.clone(),
            Vec::new(),
        ),
    );
    app.threads.thread_event_channels.insert(
        active_thread_id,
        ThreadEventChannel::new_with_session(
            THREAD_EVENT_CHANNEL_CAPACITY,
            active_session.clone(),
            Vec::new(),
        ),
    );
    app.activate_thread_channel(active_thread_id).await;
    app.chat_widget.handle_thread_session(active_session);
    while app_event_rx.try_recv().is_ok() {}

    app.handle_feedback_submitted(
        Some(origin_thread_id),
        FeedbackCategory::Bug,
        /*include_logs*/ true,
        Ok(crate::app_event::FeedbackReceipt::Uploaded {
            thread_id: "uploaded-thread".to_string(),
        }),
    )
    .await;

    assert_matches!(
        app_event_rx.try_recv(),
        Err(tokio::sync::mpsc::error::TryRecvError::Empty)
    );

    let snapshot = {
        let channel = app
            .threads
            .thread_event_channels
            .get(&origin_thread_id)
            .expect("origin thread channel should exist");
        let store = channel.store.lock().await;
        assert!(matches!(
            store.buffer.back(),
            Some(ThreadBufferedEvent::FeedbackSubmission(_))
        ));
        store.snapshot()
    };

    app.replay_thread_snapshot(snapshot, /*resume_restored_queue*/ false);

    let mut rendered_cells = Vec::new();
    while let Ok(event) = app_event_rx.try_recv() {
        if let AppEvent::InsertHistoryCell(cell) = event {
            rendered_cells.push(lines_to_single_string(&cell.display_lines(/*width*/ 120)));
        }
    }
    assert!(rendered_cells.iter().any(|cell| {
        cell.contains("• Feedback uploaded. Please open an issue using the following URL:")
            && cell.contains("uploaded-thread")
    }));
}

pub(super) fn next_history_message(
    events: &mut tokio::sync::mpsc::UnboundedReceiver<AppEvent>,
) -> String {
    let cell = std::iter::from_fn(|| events.try_recv().ok())
        .find_map(|event| match event {
            AppEvent::InsertHistoryCell(cell) => Some(cell),
            _ => None,
        })
        .expect("history message");
    lines_to_single_string(&cell.display_lines(/*width*/ 80))
}

fn next_user_turn_op(op_rx: &mut tokio::sync::mpsc::UnboundedReceiver<Op>) -> Op {
    let mut seen = Vec::new();
    while let Ok(op) = op_rx.try_recv() {
        if matches!(op, Op::UserTurn { .. }) {
            return op;
        }
        seen.push(format!("{op:?}"));
    }
    panic!("expected UserTurn op, saw: {seen:?}");
}

fn lines_to_single_string(lines: &[Line<'_>]) -> String {
    lines
        .iter()
        .map(|line| {
            line.spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn test_session_telemetry(config: &Config, model: &str) -> SessionTelemetry {
    let model_info =
        construct_model_info_offline_for_tests(model, &config.to_models_manager_config());
    SessionTelemetry::new(
        ThreadId::new(),
        model,
        model_info.slug.as_str(),
        /*account_id*/ None,
        /*account_email*/ None,
        /*auth_mode*/ None,
        "test_originator".to_string(),
        /*log_user_prompts*/ false,
        "test".to_string(),
        crate::test_support::session_source_cli(),
    )
}

#[test]
fn active_turn_not_steerable_turn_error_extracts_structured_server_error() {
    let turn_error = AppServerTurnError {
        misalignment: None,
        message: "cannot steer a review turn".to_string(),
        codex_error_info: Some(AppServerCodexErrorInfo::ActiveTurnNotSteerable {
            turn_kind: AppServerNonSteerableTurnKind::Review,
        }),
        additional_details: None,
    };
    let error = TypedRequestError::Server {
        method: "turn/steer".to_string(),
        source: JSONRPCErrorError {
            code: -32602,
            message: turn_error.message.clone(),
            data: Some(serde_json::to_value(&turn_error).expect("turn error should serialize")),
        },
    };

    assert_eq!(
        active_turn_not_steerable_turn_error(&error),
        Some(turn_error)
    );
}

#[test]
fn active_turn_steer_race_detects_missing_active_turn() {
    let error = TypedRequestError::Server {
        method: "turn/steer".to_string(),
        source: JSONRPCErrorError {
            code: -32602,
            message: "no active turn to steer".to_string(),
            data: None,
        },
    };

    assert_eq!(
        active_turn_steer_race(&error),
        Some(ActiveTurnSteerRace::Missing)
    );
    assert_eq!(active_turn_not_steerable_turn_error(&error), None);
}

#[test]
fn active_turn_steer_race_extracts_actual_turn_id_from_mismatch() {
    let error = TypedRequestError::Server {
        method: "turn/steer".to_string(),
        source: JSONRPCErrorError {
            code: -32602,
            message: "expected active turn id `turn-expected` but found `turn-actual`".to_string(),
            data: None,
        },
    };

    assert_eq!(
        active_turn_steer_race(&error),
        Some(ActiveTurnSteerRace::ExpectedTurnMismatch {
            actual_turn_id: "turn-actual".to_string(),
        })
    );
}

#[test]
fn active_turn_interrupt_race_extracts_actual_turn_id_from_mismatch() {
    let error = TypedRequestError::Server {
        method: "turn/interrupt".to_string(),
        source: JSONRPCErrorError {
            code: -32602,
            message: "expected active turn id turn-expected but found turn-actual".to_string(),
            data: None,
        },
    };

    assert_eq!(
        active_turn_interrupt_race(&error),
        Some("turn-actual".to_string())
    );
}

#[tokio::test]
async fn backtrack_selection_preserves_selected_prompt_and_requests_branch() {
    let (mut app, mut app_event_rx, _op_rx) = make_test_app_with_channels().await;

    let user_cell = |text: &str,
                     text_elements: Vec<TextElement>,
                     local_image_paths: Vec<PathBuf>,
                     remote_image_urls: Vec<Arc<str>>|
     -> Arc<dyn HistoryCell> {
        Arc::new(UserHistoryCell {
            presentation: Default::default(),
            message: text.to_string(),
            text_elements,
            local_image_paths,
            remote_image_urls,
        }) as Arc<dyn HistoryCell>
    };
    let agent_cell = |text: &str| -> Arc<dyn HistoryCell> {
        Arc::new(AgentMessageCell::new(
            vec![Line::from(text.to_string())],
            /*is_first_line*/ true,
        )) as Arc<dyn HistoryCell>
    };

    let make_header = |is_first| {
        let session = ThreadSessionState {
            system1_enabled: false,
            system1_revision: 0,
            system1_error: None,
            system1_failure_episode: 0,
            agent_role: None,
            thread_source: None,
            read_only_history: false,
            thread_settings_confirmed: true,
            confirmed_permissions: None,
            default_environment_cwd: None,
            daybreak_enabled: false,
            environment_host: crate::thread_environment_host::ThreadEnvironmentHost::Local,
            thread_id: ThreadId::new(),
            forked_from_id: None,
            fork_parent_title: None,
            thread_name: None,
            model: "gpt-test".to_string(),
            model_provider_id: "test-provider".to_string(),
            service_tier: None,
            approval_policy: AskForApproval::Never,
            approvals_reviewer: ApprovalsReviewer::User,
            permission_profile: PermissionProfile::read_only(),
            active_permission_profile: None,
            cwd: test_path_buf("/home/user/project").abs().into(),
            runtime_workspace_roots: Vec::new(),
            instruction_source_paths: Vec::new(),
            reasoning_effort: None,
            collaboration_mode: None,
            message_history: None,
            network_proxy: None,
            rollout_path: Some(PathBuf::new()),
        };
        Arc::new(new_session_info(
            app.chat_widget.config_ref(),
            &app.local_settings,
            app.chat_widget.current_model(),
            &session.model,
            &session,
            is_first,
            /*tooltip_override*/ None,
            /*auth_plan*/ None,
        )) as Arc<dyn HistoryCell>
    };

    let placeholder = "[Image #1]";
    let edited_text = format!("follow-up (edited) {placeholder}");
    let edited_range = edited_text.len().saturating_sub(placeholder.len())..edited_text.len();
    let edited_text_elements = vec![TextElement::new(
        edited_range.into(),
        /*placeholder*/ None,
    )];
    let edited_local_image_paths = vec![PathBuf::from("/tmp/fake-image.png")];

    // Simulate a transcript with duplicated history (e.g., from prior backtracks)
    // and an edited turn appended after a session header boundary.
    app.transcript_cells = vec![
        make_header(true),
        user_cell("first question", Vec::new(), Vec::new(), Vec::new()),
        agent_cell("answer first"),
        user_cell("follow-up", Vec::new(), Vec::new(), Vec::new()),
        agent_cell("answer follow-up"),
        make_header(false),
        user_cell("first question", Vec::new(), Vec::new(), Vec::new()),
        agent_cell("answer first"),
        user_cell(
            &edited_text,
            edited_text_elements.clone(),
            edited_local_image_paths.clone(),
            vec![Arc::from("https://example.com/backtrack.png")],
        ),
        agent_cell("answer edited"),
    ];

    assert_eq!(user_count(&app.transcript_cells), 2);
    let transcript_before: Vec<String> = app
        .transcript_cells
        .iter()
        .map(|cell| lines_to_single_string(&cell.display_lines(/*width*/ 80)))
        .collect();

    let base_id = ThreadId::new();
    app.chat_widget
        .handle_thread_session(crate::session_state::ThreadSessionState {
            system1_enabled: false,
            system1_revision: 0,
            system1_error: None,
            system1_failure_episode: 0,
            agent_role: None,
            thread_source: None,
            read_only_history: false,
            thread_settings_confirmed: true,
            confirmed_permissions: None,
            default_environment_cwd: None,
            daybreak_enabled: false,
            environment_host: crate::thread_environment_host::ThreadEnvironmentHost::Local,
            thread_id: base_id,
            forked_from_id: None,
            fork_parent_title: None,
            thread_name: None,
            model: "gpt-test".to_string(),
            model_provider_id: "test-provider".to_string(),
            service_tier: None,
            approval_policy: AskForApproval::Never,
            approvals_reviewer: ApprovalsReviewer::User,
            permission_profile: PermissionProfile::read_only(),
            active_permission_profile: None,
            cwd: test_path_buf("/home/user/project").abs().into(),
            runtime_workspace_roots: Vec::new(),
            instruction_source_paths: Vec::new(),
            reasoning_effort: None,
            collaboration_mode: None,
            message_history: None,
            network_proxy: None,
            rollout_path: Some(PathBuf::new()),
        });

    app.backtrack.base_id = Some(base_id);
    app.backtrack.primed = true;
    app.backtrack.nth_user_message = user_count(&app.transcript_cells).saturating_sub(1);

    let selection = app
        .confirm_backtrack_from_main()
        .expect("backtrack selection");
    let expected = BacktrackSelection {
        thread_id: base_id,
        nth_user_message: 1,
        prompt: crate::chatwidget::UserMessage {
            text: edited_text,
            local_images: vec![crate::bottom_pane::LocalImageAttachment {
                placeholder: placeholder.to_string(),
                path: edited_local_image_paths[0].clone(),
            }],
            remote_image_urls: vec![Arc::from("https://example.com/backtrack.png")],
            text_elements: edited_text_elements,
            mention_bindings: Vec::new(),
        },
    };
    assert_eq!(selection, expected);

    app.apply_backtrack_selection(selection);
    let event = std::iter::from_fn(|| app_event_rx.try_recv().ok())
        .find(|event| matches!(event, AppEvent::RevertSessionForPromptEdit { .. }))
        .expect("prompt edit fork should be requested");
    assert_matches!(
        event,
        AppEvent::RevertSessionForPromptEdit {
            thread_id,
            selected_cell,
            prompt,
        } if thread_id == expected.thread_id
            && Arc::ptr_eq(&selected_cell, &app.transcript_cells[nth_user_position(&app.transcript_cells, expected.nth_user_message).unwrap()])
            && prompt == expected.prompt
    );

    let transcript_after: Vec<String> = app
        .transcript_cells
        .iter()
        .map(|cell| lines_to_single_string(&cell.display_lines(/*width*/ 80)))
        .collect();
    assert_eq!(transcript_after, transcript_before);
}

#[tokio::test]
async fn backtrack_branch_failure_restores_selected_prompt_snapshot() {
    let (mut app, mut app_event_rx, _op_rx) = make_test_app_with_channels().await;

    app.restore_backtrack_prompt_after_revert_error(
        crate::chatwidget::UserMessage::from("edit this prompt"),
        "branch unavailable",
    );

    assert_eq!(
        app.chat_widget.composer_text_with_pending(),
        "edit this prompt"
    );
    let cell = match app_event_rx.try_recv() {
        Ok(AppEvent::InsertHistoryCell(cell)) => cell,
        other => panic!("expected InsertHistoryCell event, got {other:?}"),
    };
    let rendered = lines_to_single_string(&cell.display_lines(/*width*/ 80));
    assert_app_snapshot!(
        "backtrack_branch_failure_restores_selected_prompt",
        rendered
    );
}

#[tokio::test]
async fn remote_resume_current_cwd_rejection_snapshot() -> Result<()> {
    let (mut app, mut app_event_rx, _op_rx) = make_test_app_with_channels().await;
    std::fs::write(
        app.config.codex_home.join("config.toml"),
        "[tui]\nresume_cwd = \"current\"\n",
    )?;
    app.app_server_target = crate::AppServerTarget::Remote {
        endpoint: crate::RemoteAppServerEndpoint::WebSocket {
            websocket_url: "ws://127.0.0.1:4500".to_string(),
            auth_token: None,
        },
    };
    let mut app_server = Box::pin(crate::start_embedded_app_server_for_picker(&app.config)).await?;
    let backend_id = app_server.backend_id();
    let mut tui = crate::tui::test_support::make_test_tui()?;

    let control = app
        .resume_target_session(
            &mut tui,
            &mut app_server,
            crate::resume_picker::SessionTarget {
                backend_id,
                path: None,
                thread_id: ThreadId::new(),
                cwd: None,
                history_mode: None,
            },
        )
        .await?;

    assert!(matches!(control, AppRunControl::Continue));
    let cell = match app_event_rx.try_recv() {
        Ok(AppEvent::InsertHistoryCell(cell)) => cell,
        other => panic!("expected InsertHistoryCell event, got {other:?}"),
    };
    let rendered = lines_to_single_string(&cell.display_lines(/*width*/ 80));
    assert_app_snapshot!("remote_resume_current_cwd_rejected", rendered);
    app_server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn remote_exec_resume_current_cwd_is_rejected() -> Result<()> {
    let (mut app, mut app_event_rx, _op_rx) = make_test_app_with_channels().await;
    std::fs::write(
        app.config.codex_home.join("config.toml"),
        "[tui]\nresume_cwd = \"current\"\n",
    )?;
    app.environment_manager = Arc::new(
        EnvironmentManager::create_for_tests(
            Some("ws://127.0.0.1:8765".to_string()),
            Some(codex_exec_server::ExecServerRuntimeOptions::new(
                std::env::current_exe()?,
            )?),
        )
        .await,
    );
    let mut app_server = Box::pin(crate::start_embedded_app_server_for_picker(&app.config)).await?;
    let backend_id = app_server.backend_id();
    let mut tui = crate::tui::test_support::make_test_tui()?;

    let control = app
        .resume_target_session(
            &mut tui,
            &mut app_server,
            crate::resume_picker::SessionTarget {
                backend_id,
                path: None,
                thread_id: ThreadId::new(),
                cwd: None,
                history_mode: None,
            },
        )
        .await?;

    assert!(matches!(control, AppRunControl::Continue));
    let cell = match app_event_rx.try_recv() {
        Ok(AppEvent::InsertHistoryCell(cell)) => cell,
        other => panic!("expected InsertHistoryCell event, got {other:?}"),
    };
    let rendered = lines_to_single_string(&cell.display_lines(/*width*/ 80));
    assert_eq!(
        rendered,
        "■ `tui.resume_cwd = \"current\"` requires `--cd` when using a remote workspace"
    );
    app_server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn in_app_resume_session_cwd_without_metadata_is_non_fatal() -> Result<()> {
    let (mut app, mut app_event_rx, _op_rx) = make_test_app_with_channels().await;
    std::fs::write(
        app.config.codex_home.join("config.toml"),
        "[tui]\nresume_cwd = \"session\"\n",
    )?;
    let active_thread_id = app.chat_widget.thread_id();
    app.chat_widget.insert_str("keep this draft");
    let mut app_server = Box::pin(crate::start_embedded_app_server_for_picker(&app.config)).await?;
    let backend_id = app_server.backend_id();
    let mut tui = crate::tui::test_support::make_test_tui()?;

    let control = app
        .resume_target_session(
            &mut tui,
            &mut app_server,
            crate::resume_picker::SessionTarget {
                backend_id,
                path: None,
                thread_id: ThreadId::new(),
                cwd: None,
                history_mode: None,
            },
        )
        .await?;

    assert!(matches!(control, AppRunControl::Continue));
    assert_eq!(app.chat_widget.thread_id(), active_thread_id);
    assert_eq!(
        app.chat_widget.composer_text_with_pending(),
        "keep this draft"
    );
    let cell = match app_event_rx.try_recv() {
        Ok(AppEvent::InsertHistoryCell(cell)) => cell,
        other => panic!("expected InsertHistoryCell event, got {other:?}"),
    };
    let rendered = lines_to_single_string(&cell.display_lines(/*width*/ 100));
    assert_app_snapshot!("in_app_resume_session_cwd_without_metadata", rendered);
    app_server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn remote_resume_keeps_server_only_cwd_out_of_local_config() -> Result<()> {
    use codex_config::types::BuiltinStatusLine;
    use codex_config::types::StatusLineProviderId;
    use codex_config::types::StatusLineSelection;

    // Keep the large setup and resume futures off the Windows test stack.
    let (mut app, mut events, _op_rx) = Box::pin(make_test_app_with_channels()).await;
    let local_cwd = app.config.cwd.to_path_buf();
    let local_workspace_roots = Box::pin(app.rebuild_config_for_cwd(local_cwd.clone()))
        .await?
        .workspace_roots;
    let filename_timestamp = "2025-01-05T12-00-00";
    let thread_id = app_test_support::create_fake_rollout(
        app.config.codex_home.as_path(),
        filename_timestamp,
        "2025-01-05T12:00:00Z",
        "Saved user message",
        Some(&app.config.model_provider_id),
        /*git_info*/ None,
    )
    .expect("materialized rollout should be created");
    let rollout_path = app_test_support::rollout_path(
        app.config.codex_home.as_path(),
        filename_timestamp,
        &thread_id,
    );
    app.app_server_target = crate::AppServerTarget::Remote {
        endpoint: crate::resolve_remote_addr("ws://127.0.0.1:4500")?,
    };
    let remote_workspace = tempdir()?;
    let remote_cwd = remote_workspace.path().canonicalize()?;
    crate::legacy_core::config::set_project_trust_level(
        app.config.codex_home.as_path(),
        &remote_cwd,
        codex_protocol::config_types::TrustLevel::Trusted,
    )
    .map_err(std::io::Error::other)?;
    let mut server_config = app.config.clone();
    server_config.cwd = remote_cwd.clone().abs();
    let (server, _requests, proxy) =
        Box::pin(session_lifecycle_requests::start_recording_remote_app_server(&server_config))
            .await?;
    let mut app_server = server.with_remote_cwd_override(Some(remote_cwd.clone()));
    let backend_id = app_server.backend_id();
    Box::pin(app_server.resume_thread(
        &app.local_settings,
        server_config,
        ThreadId::from_string(&thread_id)?,
        crate::app_server_session::ResumeModelSettings::RestoreFromThread,
    ))
    .await?;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    app.runtime_approval_policy_override = Some(RuntimeApprovalPolicyOverride::Explicit(
        AskForApproval::Never,
    ));
    let mut prior_config = app.config.clone();
    prior_config
        .permissions
        .set_permission_profile(PermissionProfile::read_only())?;
    app.runtime_permission_profile_override = Some(
        RuntimePermissionProfileOverride::from_restored_config(&prior_config),
    );

    let target = crate::resume_picker::SessionTarget {
        backend_id,
        path: Some(rollout_path),
        thread_id: ThreadId::from_string(&thread_id)?,
        cwd: None,
        history_mode: None,
    };
    app.harness_overrides.cwd = Some(local_cwd.clone());
    Box::pin(app.resume_target_session(&mut tui, &mut app_server, target.clone())).await?;
    assert_eq!(app.active_thread_id(), None);
    insta::assert_snapshot!(
        next_history_message(&mut events),
        @"■ Cannot verify saved permissions when resuming in a different remote directory."
    );
    app.harness_overrides.cwd = Some(remote_cwd.clone());
    let control =
        Box::pin(app.resume_target_session(&mut tui, &mut app_server, target.clone())).await?;

    assert!(matches!(control, AppRunControl::Continue));
    assert_eq!(app.active_thread_id(), Some(target.thread_id));
    assert_eq!(app.harness_overrides.cwd, Some(remote_cwd));
    assert!(!crate::session_resume::cwds_differ(
        app.config.cwd.as_path(),
        &local_cwd,
    ));
    assert_eq!(app.config.workspace_roots, local_workspace_roots);
    assert_eq!(app.runtime_approval_policy_override, None);
    assert!(app.runtime_permission_profile_override.is_none());

    // Preparing this stored remote from an embedded conversation still uses its client preferences.
    let mut stored = app.backend_settings();
    let remote_home = tempdir()?;
    let profile = stored.local_settings.codex_home.join("work.config.toml");
    let managed = stored.local_settings.codex_home.join("managed.toml");
    std::fs::write(
        &profile,
        "[tui]\nstatus_line_provider = { server = 'work', tool = 'usage' }\n",
    )?;
    app.loader_overrides = LoaderOverrides {
        user_config_path: Some(profile),
        user_config_profile: Some("work".parse()?),
        ..LoaderOverrides::with_managed_config_path_for_tests(managed.to_path_buf())
    };
    stored.config.codex_home = remote_home.path().to_path_buf().abs();
    app.app_server_target = crate::AppServerTarget::Embedded;
    let (_, local) = Box::pin(app.resume_config_for_target(
        &mut tui,
        &mut app_server,
        &target,
        super::resume_preparation::ResumeSource::Backend(&stored),
    ))
    .await
    .expect("prepare stored remote");
    assert_eq!(local.codex_home, stored.local_settings.codex_home);
    assert_eq!(
        local.tui.status_line_provider.as_deref(),
        Some(&StatusLineSelection::Mcp(StatusLineProviderId {
            server: "work".into(),
            tool: "usage".into(),
        })),
    );
    std::fs::write(managed, "[tui]\nstatus_line_provider = 'default'\n")?;
    app.refresh_in_memory_config_from_disk().await?;
    assert_eq!(
        app.chat_widget
            .local_settings
            .tui
            .status_line_provider
            .as_deref(),
        Some(&StatusLineSelection::Builtin(BuiltinStatusLine::Default)),
    );
    app_server.shutdown().await?;
    proxy.await??;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn in_app_resume_uses_configured_or_explicit_cwd() -> Result<()> {
    let temp_dir = tempdir()?;
    let codex_home = temp_dir.path().join("codex-home");
    let launch_cwd = temp_dir.path().join("launch");
    let active_cwd = temp_dir.path().join("active");
    let session_cwd = temp_dir.path().join("session");
    let explicit_cwd = temp_dir.path().join("explicit");
    let runtime_cwd = temp_dir.path().join("runtime");
    for directory in [
        &codex_home,
        &launch_cwd,
        &active_cwd,
        &session_cwd,
        &explicit_cwd,
        &runtime_cwd,
    ] {
        std::fs::create_dir_all(directory)?;
    }
    let mut local_app_server = None;
    let mut remote_app_server = None;

    for (configured_mode, has_explicit_cwd, has_remote_exec, has_runtime_cwd, expected_directory) in [
        ("current", false, false, false, "launch"),
        ("session", false, false, false, "session"),
        ("session", true, false, false, "explicit"),
        ("session", false, true, false, "session"),
        ("session", true, true, false, "explicit"),
        ("current", false, false, true, "runtime"),
        ("current", true, false, true, "runtime"),
        ("session", false, false, true, "session"),
        ("session", true, false, true, "runtime"),
    ] {
        std::fs::write(
            codex_home.join("config.toml"),
            format!("[tui]\nresume_cwd = \"{configured_mode}\"\n"),
        )?;
        for cwd in [
            &launch_cwd,
            &active_cwd,
            &session_cwd,
            &explicit_cwd,
            &runtime_cwd,
        ] {
            crate::legacy_core::config::set_project_trust_level(
                &codex_home,
                cwd,
                codex_protocol::config_types::TrustLevel::Trusted,
            )
            .map_err(std::io::Error::other)?;
        }
        let config = ConfigBuilder::default()
            .codex_home(codex_home.clone())
            .loader_overrides(LoaderOverrides::without_managed_config_for_tests())
            .harness_overrides(ConfigOverrides {
                cwd: Some(active_cwd.clone()),
                ..Default::default()
            })
            .build()
            .await?;
        let filename_timestamp = "2025-01-05T12-00-00";
        let thread_id = app_test_support::create_fake_rollout(
            &codex_home,
            filename_timestamp,
            "2025-01-05T12:00:00Z",
            "Saved user message",
            Some(&config.model_provider_id),
            /*git_info*/ None,
        )
        .expect("materialized rollout should be created");
        let rollout_path =
            app_test_support::rollout_path(&codex_home, filename_timestamp, &thread_id);
        let mut rollout_lines = std::fs::read_to_string(&rollout_path)?
            .lines()
            .map(serde_json::from_str::<serde_json::Value>)
            .collect::<std::result::Result<Vec<_>, _>>()?;
        rollout_lines[0]["payload"]["cwd"] = serde_json::to_value(&session_cwd)?;
        std::fs::write(
            &rollout_path,
            format!(
                "{}\n",
                rollout_lines
                    .into_iter()
                    .map(|line| line.to_string())
                    .collect::<Vec<_>>()
                    .join("\n")
            ),
        )?;
        let thread_id = ThreadId::from_string(&thread_id)?;
        let environment_manager = if has_remote_exec {
            Arc::new(
                EnvironmentManager::create_for_tests(
                    Some("ws://127.0.0.1:8765".to_string()),
                    Some(codex_exec_server::ExecServerRuntimeOptions::new(
                        std::env::current_exe()?,
                    )?),
                )
                .await,
            )
        } else {
            Arc::new(EnvironmentManager::default_for_tests())
        };
        let server = if has_remote_exec {
            &mut remote_app_server
        } else {
            &mut local_app_server
        };
        let app_server = match server {
            Some(server) => server,
            slot @ None => slot.insert(
                crate::start_app_server_for_picker(
                    crate::backend_id::BackendId::new(),
                    &config,
                    &crate::AppServerTarget::Embedded,
                    Vec::new(),
                    LoaderOverrides::without_managed_config_for_tests(),
                    Arc::clone(&environment_manager),
                )
                .await?,
            ),
        };
        let backend_id = app_server.backend_id();
        let (mut app, _app_event_rx, _op_rx) = make_test_app_with_channels().await;
        app.config = config;
        app.launch_cwd = launch_cwd.clone();
        app.environment_manager = environment_manager;
        app.harness_overrides.cwd = has_explicit_cwd.then_some(explicit_cwd.clone());
        app.runtime_working_directory_override = has_runtime_cwd.then_some(runtime_cwd.clone());
        app.configure_test_session_quiet(test_thread_session(ThreadId::new(), active_cwd.clone()));
        let mut tui = crate::tui::test_support::make_test_tui()?;

        let settings = app.backend_settings();
        // Prepare a destination while another backend owns the displayed configuration.
        let other_home = tempdir()?;
        app.config.codex_home = other_home.path().to_path_buf().abs();
        let active_settings = (app.config.clone(), app.local_settings.clone());
        let active_thread_id = app.chat_widget.thread_id();
        app.chat_widget
            .insert_str("keep this draft until attachment");
        let prepared = match app
            .prepare_target_session(
                &mut tui,
                app_server,
                &crate::resume_picker::SessionTarget {
                    backend_id,
                    path: Some(rollout_path),
                    thread_id,
                    cwd: None,
                    history_mode: None,
                },
                super::resume_preparation::ResumeSource::Backend(&settings),
            )
            .await
        {
            Ok(prepared) => prepared,
            Err(_) => panic!("saved thread should be ready for attachment"),
        };
        assert_eq!(
            (&app.config, &app.local_settings),
            (&active_settings.0, &active_settings.1)
        );
        assert_eq!(app.chat_widget.thread_id(), active_thread_id);
        assert_eq!(
            app.chat_widget.composer_text_with_pending(),
            "keep this draft until attachment"
        );
        assert_eq!(app.chat_widget.config_ref().cwd.as_path(), active_cwd);
        let control = app
            .activate_prepared_session(&mut tui, app_server, prepared)
            .await?;

        assert!(matches!(control, AppRunControl::Continue));
        let expected_cwd = temp_dir.path().join(expected_directory);
        assert!(!crate::session_resume::cwds_differ(
            app.config.cwd.as_path(),
            &expected_cwd,
        ));
        assert!(!crate::session_resume::cwds_differ(
            app.chat_widget.config_ref().cwd.as_path(),
            &expected_cwd,
        ));
        assert_eq!(app.chat_widget.thread_id(), Some(thread_id));
    }

    if let Some(app_server) = local_app_server {
        app_server.shutdown().await?;
    }
    if let Some(app_server) = remote_app_server {
        app_server.shutdown().await?;
    }

    Ok(())
}

#[tokio::test]
async fn remembered_current_cwd_stays_at_launch_across_in_app_resumes() -> Result<()> {
    let temp_dir = tempdir()?;
    let codex_home = temp_dir.path().join("codex-home");
    let launch_cwd = temp_dir.path().join("launch");
    let active_cwd = temp_dir.path().join("active");
    let first_session_cwd = temp_dir.path().join("first-session");
    let second_session_cwd = temp_dir.path().join("second-session");
    std::fs::create_dir_all(&codex_home)?;
    std::fs::create_dir_all(&launch_cwd)?;
    std::fs::create_dir_all(&active_cwd)?;
    std::fs::create_dir_all(&first_session_cwd)?;
    std::fs::create_dir_all(&second_session_cwd)?;
    crate::legacy_core::config::set_project_trust_level(
        &codex_home,
        &launch_cwd,
        codex_protocol::config_types::TrustLevel::Trusted,
    )
    .map_err(std::io::Error::other)?;
    let config = ConfigBuilder::default()
        .codex_home(codex_home.clone())
        .loader_overrides(LoaderOverrides::without_managed_config_for_tests())
        .harness_overrides(ConfigOverrides {
            cwd: Some(active_cwd.clone()),
            ..Default::default()
        })
        .build()
        .await?;
    let immediately_selected_cwd = crate::cwd_prompt::CwdSelection::CurrentAndRemember
        .selected_cwd(&active_cwd, &first_session_cwd, &launch_cwd);
    assert!(!crate::session_resume::cwds_differ(
        immediately_selected_cwd,
        &launch_cwd,
    ));
    crate::legacy_core::config::edit::ConfigEditsBuilder::for_config(&config)
        .set_resume_cwd(codex_config::types::ResumeCwdMode::Current)
        .apply()
        .await
        .map_err(std::io::Error::other)?;

    let backend_id = crate::backend_id::BackendId::new();
    let mut targets = Vec::new();
    for (filename_timestamp, metadata_timestamp, session_cwd) in [
        (
            "2025-01-05T12-00-00",
            "2025-01-05T12:00:00Z",
            first_session_cwd,
        ),
        (
            "2025-01-05T12-01-00",
            "2025-01-05T12:01:00Z",
            second_session_cwd,
        ),
    ] {
        let thread_id = app_test_support::create_fake_rollout(
            &codex_home,
            filename_timestamp,
            metadata_timestamp,
            "Saved user message",
            Some(&config.model_provider_id),
            /*git_info*/ None,
        )
        .expect("materialized rollout should be created");
        let rollout_path =
            app_test_support::rollout_path(&codex_home, filename_timestamp, &thread_id);
        let mut rollout_lines = std::fs::read_to_string(&rollout_path)?
            .lines()
            .map(serde_json::from_str::<serde_json::Value>)
            .collect::<std::result::Result<Vec<_>, _>>()?;
        rollout_lines[0]["payload"]["cwd"] = serde_json::to_value(&session_cwd)?;
        std::fs::write(
            &rollout_path,
            format!(
                "{}\n",
                rollout_lines
                    .into_iter()
                    .map(|line| line.to_string())
                    .collect::<Vec<_>>()
                    .join("\n")
            ),
        )?;
        targets.push(crate::resume_picker::SessionTarget {
            backend_id,
            path: Some(rollout_path),
            thread_id: ThreadId::from_string(&thread_id)?,
            cwd: None,
            history_mode: None,
        });
    }
    let mut app_server = Box::pin(crate::start_app_server_for_picker(
        backend_id,
        &config,
        &crate::AppServerTarget::Embedded,
        Vec::new(),
        LoaderOverrides::without_managed_config_for_tests(),
        Arc::new(EnvironmentManager::default_for_tests()),
    ))
    .await?;
    let (mut app, _app_event_rx, _op_rx) = Box::pin(make_test_app_with_channels()).await;
    app.config = config;
    app.launch_cwd = launch_cwd.clone();
    app.configure_test_session_quiet(test_thread_session(ThreadId::new(), active_cwd));
    let mut tui = crate::tui::test_support::make_test_tui()?;

    for target_session in targets {
        let control =
            Box::pin(app.resume_target_session(&mut tui, &mut app_server, target_session)).await?;

        assert!(matches!(control, AppRunControl::Continue));
        assert!(!crate::session_resume::cwds_differ(
            app.config.cwd.as_path(),
            &launch_cwd,
        ));
        assert!(!crate::session_resume::cwds_differ(
            app.chat_widget.config_ref().cwd.as_path(),
            &launch_cwd,
        ));
    }
    app_server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn prompt_edit_reverts_earlier_and_first_visible_prompts_in_place() -> Result<()> {
    // Allocate the whole scenario before Tokio polls it on the test thread.
    boxed_future!(prompt_edit_reverts_earlier_and_first_visible_prompts_in_place_scenario()).await
}

async fn prompt_edit_reverts_earlier_and_first_visible_prompts_in_place_scenario() -> Result<()> {
    use codex_protocol::items::TurnItem;
    use codex_protocol::items::UserMessageItem;
    use codex_protocol::models::ImageReference;
    use codex_protocol::protocol::ItemCompletedEvent;
    use codex_protocol::user_input::UserInput;
    let (mut app, mut app_event_rx, _op_rx) = make_test_app_with_channels().await;
    let config = app.chat_widget.config_ref().clone();
    let filename_ts = "2025-01-05T12-00-00";
    let source_thread_id = app_test_support::create_fake_paginated_rollout(
        config.codex_home.as_path(),
        filename_ts,
        "2025-01-05T12:00:00Z",
        "unused preview",
        Some(config.model_provider_id.as_str()),
        /*git_info*/ None,
    )
    .expect("materialized rollout should be created");
    let source_path =
        app_test_support::rollout_path(config.codex_home.as_path(), filename_ts, &source_thread_id);
    let session_meta = std::fs::read_to_string(&source_path)?
        .lines()
        .next()
        .expect("fake rollout should have session metadata")
        .to_string();
    std::fs::write(&source_path, format!("{session_meta}\n"))?;
    for (turn_id, message, images, local_images) in [
        ("turn-0", "older prompt", None, Vec::new()),
        ("turn-1", "retained prompt", None, Vec::new()),
        (
            "turn-2",
            "selected prompt [Image #1]",
            Some(vec![Arc::from("https://example.com/backtrack.png")]),
            vec![PathBuf::from("/tmp/fake-image.png")],
        ),
        (
            "turn-3",
            "selected prompt [Image #1]",
            Some(vec![Arc::from("https://example.com/backtrack.png")]),
            vec![PathBuf::from("/tmp/fake-image.png")],
        ),
    ] {
        let mut content = vec![UserInput::Text {
            text: message.to_string(),
            text_elements: Vec::new(),
        }];
        content.extend(
            images
                .into_iter()
                .flatten()
                .map(|image_url| UserInput::Image {
                    image: ImageReference::Inline { image_url },
                    detail: None,
                }),
        );
        content.extend(
            local_images
                .into_iter()
                .map(|path| UserInput::LocalImage { path, detail: None }),
        );
        for item in [
            RolloutItem::EventMsg(EventMsg::TurnStarted(TurnStartedEvent {
                turn_attribution: None,
                turn_id: turn_id.to_string(),
                client_turn_id: None,
                root_turn_id: None,
                trace_id: None,
                started_at: None,
                model_context_window: None,
                collaboration_mode_kind: ModeKind::default(),
            })),
            RolloutItem::EventMsg(EventMsg::ItemCompleted(ItemCompletedEvent {
                content_token_count: None,
                thread_id: ThreadId::from_string(&source_thread_id)?,
                turn_id: turn_id.to_string(),
                item: TurnItem::UserMessage(UserMessageItem {
                    id: format!("user-{turn_id}"),
                    client_id: None,
                    content,
                }),
                started_at_ms: None,
                completed_at_ms: 0,
            })),
            RolloutItem::EventMsg(EventMsg::TurnComplete(TurnCompleteEvent {
                root_turn_id: None,
                turn_id: turn_id.to_string(),
                client_turn_id: None,
                last_agent_message: None,
                error: None,
                started_at: None,
                completed_at: None,
                duration_ms: None,
                time_to_first_token_ms: None,
            })),
        ] {
            codex_rollout::append_rollout_item_to_path(&source_path, &item).await?;
        }
    }

    let source_thread_id = ThreadId::from_string(&source_thread_id)?;
    // The only loaded item from turn-0 was recorded after turn-3 began.
    // The first rewind drops it, so it cannot anchor the second rewind.
    codex_rollout::append_rollout_item_to_path(
        &source_path,
        &RolloutItem::EventMsg(EventMsg::ItemCompleted(ItemCompletedEvent {
            content_token_count: None,
            thread_id: source_thread_id,
            turn_id: "turn-0".into(),
            item: TurnItem::Reasoning(codex_protocol::items::ReasoningItem {
                id: "late-result".into(),
                summary_text: Vec::new(),
                raw_content: Vec::new(),
            }),
            started_at_ms: None,
            completed_at_ms: 0,
        })),
    )
    .await?;
    let mut app_server = Box::pin(crate::start_embedded_app_server_for_picker(&config)).await?;
    // Bound fixture hydration independently from the owned viewport exercised below.
    // Inline hydration's row cap leaves the oldest prompt on an unloaded page.
    let mut local_settings = crate::test_support::client_settings(&config);
    local_settings.transcript_mode = crate::transcript_mode::TranscriptMode::Terminal;
    local_settings.tui.alternate_screen = codex_config::types::AltScreenMode::Never;
    local_settings.tui.terminal_resize_reflow_max_rows = Some(3);
    let started = app_server
        .resume_thread(
            &local_settings,
            config.clone(),
            source_thread_id,
            crate::app_server_session::ResumeModelSettings::Launch {
                model: None,
                effort: None,
            },
        )
        .await?;
    assert!(app_server.has_older_history(source_thread_id));
    let selected_turn = started.turns[3].clone();
    app.enqueue_primary_thread_session(started.session, started.turns)
        .await?;
    app.scrollback_has_older_history = app_server.has_older_history(source_thread_id);
    {
        let mut store = app
            .threads
            .thread_event_channels
            .get(&source_thread_id)
            .expect("source thread event channel")
            .store
            .lock()
            .await;
        // The selected prompt can outlive its bounded replay-buffer entries.
        store.turns.truncate(/*len*/ 2);
        store.push_notification(turn_started_notification(
            source_thread_id,
            &selected_turn.id,
        ));
        for item in selected_turn.items {
            store.push_notification(ServerNotification::ItemCompleted(
                codex_app_server_protocol::ItemCompletedNotification::new(
                    source_thread_id.to_string(),
                    selected_turn.id.clone(),
                    item.payload,
                    /*started_at_ms*/ None,
                    /*completed_at_ms*/ 0,
                ),
            ));
        }
        store.push_notification(turn_completed_notification(
            source_thread_id,
            &selected_turn.id,
            TurnStatus::Interrupted,
        ));
    }
    while let Ok(event) = app_event_rx.try_recv() {
        if let AppEvent::InsertHistoryCell(cell) = event {
            app.transcript_cells.push(Arc::from(cell));
        }
    }
    assert_eq!(crate::app_backtrack::user_count(&app.transcript_cells), 2);
    let child_id = ThreadId::new();
    let child = Arc::clone(&app.ensure_thread_channel(child_id).store);
    let goal = app_server
        .thread_goal_set(
            source_thread_id,
            Some("Keep this goal".into()),
            Some(codex_app_server_protocol::ThreadGoalStatus::Paused),
            /*token_budget*/ None,
        )
        .await?
        .goal;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    tui.set_owned_screen(/*owned*/ true)?;
    let size = Size::new(/*width*/ 80, /*height*/ 24);
    app.render_owned_transcript(&mut tui, size)?;
    app.scroll_transcript(/*rows*/ -1);
    app.render_owned_transcript(&mut tui, size)?;
    // Freeze a visible selection before the same thread's authoritative history changes.
    let selected_row = crate::custom_terminal::test_support::last_rendered_buffer(&tui.terminal)
        .content()
        .chunks(usize::from(size.width))
        .position(|row| {
            row.iter()
                .map(ratatui::buffer::Cell::symbol)
                .collect::<String>()
                .contains("selected prompt")
        })
        .expect("selected prompt should be visible") as u16;
    for (kind, column) in [
        (
            crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
            2,
        ),
        (
            crossterm::event::MouseEventKind::Drag(crossterm::event::MouseButton::Left),
            8,
        ),
    ] {
        let thread_view = app.thread_views.current_mut();
        thread_view.transcript_view.handle_mouse(
            crossterm::event::MouseEvent {
                kind,
                column,
                row: selected_row,
                modifiers: KeyModifiers::NONE,
            },
            &thread_view.transcript_cells,
        );
    }
    assert!(app.selected_transcript_text().is_some());
    let prompt = crate::chatwidget::UserMessage {
        text: "selected prompt [Image #1]".to_string(),
        local_images: vec![crate::bottom_pane::LocalImageAttachment {
            placeholder: "[Image #1]".to_string(),
            path: PathBuf::from("/tmp/fake-image.png"),
        }],
        remote_image_urls: vec![Arc::from("https://example.com/backtrack.png")],
        text_elements: Vec::new(),
        mention_bindings: Vec::new(),
    };

    Box::pin(app.handle_event(
        &mut tui,
        &mut app_server,
        AppEvent::UpdateModel("gpt-5.4".into()),
    ))
    .await?;
    app.app_server_target = crate::AppServerTarget::Remote {
        endpoint: crate::RemoteAppServerEndpoint::WebSocket {
            websocket_url: "ws://127.0.0.1:4500".to_string(),
            auth_token: None,
        },
    };
    let before = app_server
        .thread_read(source_thread_id, /*include_turns*/ true)
        .await?;
    for text in [None, Some("/help"), Some(" \t!")] {
        let mut remote_prompt = prompt.clone();
        if let Some(text) = text {
            remote_prompt.text = text.into();
            remote_prompt.local_images.clear();
        }
        Box::pin(app.handle_event(
            &mut tui,
            &mut app_server,
            AppEvent::RevertSessionForPromptEdit {
                thread_id: source_thread_id,
                selected_cell: Arc::clone(
                    &app.transcript_cells
                        [nth_user_position(&app.transcript_cells, /*nth*/ 1).unwrap()],
                ),
                prompt: remote_prompt,
            },
        ))
        .await?;
        assert!(app.chat_widget.composer_is_empty());
        assert_eq!(
            app_server
                .thread_read(source_thread_id, /*include_turns*/ true)
                .await?
                .turns,
            before.turns
        );
    }
    app.app_server_target = crate::AppServerTarget::Embedded;
    let selection = AppEvent::RevertSessionForPromptEdit {
        thread_id: source_thread_id,
        selected_cell: Arc::clone(
            &app.transcript_cells[nth_user_position(&app.transcript_cells, /*nth*/ 1).unwrap()],
        ),
        prompt: prompt.clone(),
    };
    // A queued page shifts both identical prompts before confirmation is dispatched.
    let cursor = app_server
        .begin_older_history_page(source_thread_id)
        .expect("older page");
    let page = app_server
        .thread_items_page(
            source_thread_id,
            /*turn_id*/ None,
            Some(cursor.clone()),
            /*limit*/ 1,
        )
        .await?;
    app.handle_older_history_page(
        &mut tui,
        &mut app_server,
        source_thread_id,
        &cursor,
        Ok(page),
    )
    .await?;
    let control = Box::pin(app.handle_event(&mut tui, &mut app_server, selection)).await?;

    while let Ok(event) = app_event_rx.try_recv() {
        match event {
            AppEvent::InsertHistoryCell(cell) => app.transcript_cells.push(Arc::from(cell)),
            event @ AppEvent::FinishPromptRevert { .. } => {
                Box::pin(app.handle_event(&mut tui, &mut app_server, event)).await?;
            }
            _ => {}
        }
    }
    assert_eq!(
        (
            app.transcript_view.is_following(),
            app.selected_transcript_text()
        ),
        (true, None),
    );
    let bottom = app.render_owned_transcript(&mut tui, size)?;
    let buffer = crate::custom_terminal::test_support::last_rendered_buffer(&tui.terminal);
    let transcript = buffer
        .content()
        .chunks(usize::from(size.width))
        .take(usize::from(bottom.y))
        .map(|row| {
            row.iter()
                .map(ratatui::buffer::Cell::symbol)
                .collect::<String>()
                .trim_end()
                .to_string()
        })
        .collect::<Vec<_>>()
        .join("\n");
    let transcript = normalize_snapshot_paths(transcript).replace(CODEX_CLI_VERSION, "<VER>");
    insta::assert_snapshot!("owned_prompt_revert_retained_history", transcript);
    assert!(Arc::ptr_eq(
        &child,
        &app.threads.thread_event_channels[&child_id].store
    ));
    assert_eq!(app.chat_widget.current_model(), "gpt-5.4");
    assert!(render_bottom_popup(&app.chat_widget, /*width*/ 120).contains("Goal paused"));
    assert!(matches!(control, AppRunControl::Continue));
    let reverted_thread_id = app
        .chat_widget
        .thread_id()
        .expect("prompt edit should keep the current thread");
    assert_eq!(reverted_thread_id, source_thread_id);
    assert_eq!(app.chat_widget.composer_text_with_pending(), prompt.text);
    assert_eq!(
        app.chat_widget.remote_image_urls(),
        prompt.remote_image_urls
    );
    assert_eq!(
        app_server
            .thread_read(reverted_thread_id, /*include_turns*/ true)
            .await?
            .turns
            .iter()
            .map(|turn| turn.id.as_str())
            .collect::<Vec<_>>(),
        vec!["turn-0", "turn-1", "turn-2"]
    );

    let history = app
        .transcript_cells
        .iter()
        .map(|cell| lines_to_single_string(&cell.display_lines(/*width*/ 120)))
        .collect::<Vec<_>>();
    let retained_index = history
        .iter()
        .position(|line| line.contains("retained prompt"))
        .expect("revert should keep the earlier prompt");
    let notice_index = history
        .iter()
        .position(|line| {
            line == "• Conversation reverted to this point. File changes are unchanged."
        })
        .expect("prompt edit should emit the revert notice");
    assert!(retained_index < notice_index);
    assert!(
        !history
            .iter()
            .any(|line| line.contains("Thread forked from"))
    );
    // Editing the first visible prompt also discards search state from the removed window.
    app.transcript_view.begin_search();
    assert!(app.transcript_view.is_search_editing());
    app.chat_widget.restore_thread_input_state(
        /*input_state*/ None,
        crate::chatwidget::ThreadInputStateRestoreMode {
            preserve_in_flight_turn: false,
        },
    );
    Box::pin(app.handle_event(
        &mut tui,
        &mut app_server,
        AppEvent::RevertSessionForPromptEdit {
            thread_id: source_thread_id,
            selected_cell: Arc::clone(
                &app.transcript_cells[nth_user_position(&app.transcript_cells, /*nth*/ 0).unwrap()],
            ),
            prompt: "retained prompt".into(),
        },
    ))
    .await?;
    while let Ok(event) = app_event_rx.try_recv() {
        if matches!(event, AppEvent::FinishPromptRevert { .. }) {
            Box::pin(app.handle_event(&mut tui, &mut app_server, event)).await?;
        }
    }
    assert!(!app.transcript_view.is_search_editing());
    assert!(app.transcript_view.is_following());
    assert_eq!(app.chat_widget.thread_id(), Some(source_thread_id));
    assert_eq!(
        app.chat_widget.composer_text_with_pending(),
        "retained prompt"
    );
    assert_eq!(crate::app_backtrack::user_count(&app.transcript_cells), 0);
    assert_eq!(
        app_server
            .thread_read(source_thread_id, /*include_turns*/ true)
            .await?
            .turns
            .iter()
            .map(|turn| turn.id.as_str())
            .collect::<Vec<_>>(),
        vec!["turn-0"]
    );
    tui.set_owned_screen(/*owned*/ true)?;
    app.handle_tui_event(&mut tui, &mut app_server, TuiEvent::Draw)
        .await?;
    assert_eq!(
        app.transcript_view.history,
        crate::pager_overlay::TranscriptHistoryState::LoadingOlder
    );
    loop {
        let event = app_event_rx.recv().await.expect("older history page");
        if let AppEvent::OlderThreadHistoryLoaded { .. } = event {
            Box::pin(app.handle_event(&mut tui, &mut app_server, event)).await?;
            break;
        }
    }
    tui.set_owned_screen(/*owned*/ false)?;
    let prompts = app
        .transcript_cells
        .iter()
        .filter_map(|cell| {
            cell.as_any()
                .downcast_ref::<crate::history_cell::UserHistoryCell>()
        })
        .map(|cell| cell.message.as_str())
        .collect::<Vec<_>>();
    assert_eq!(prompts, vec!["older prompt"]);
    assert!(!app_server.has_older_history(source_thread_id));
    assert_eq!(
        app_server.thread_goal_get(source_thread_id).await?.goal,
        Some(goal)
    );
    tui.set_owned_screen(/*owned*/ false)?;
    app_server.shutdown().await?;

    Ok(())
}

#[tokio::test]
async fn replay_thread_snapshot_replays_turn_history_in_order() {
    let (mut app, mut app_event_rx, _op_rx) = make_test_app_with_channels().await;
    let thread_id = ThreadId::new();
    app.replay_thread_snapshot(
        ThreadEventSnapshot {
            output_tps: None,
            inferred_session: false,
            delegated_turns: Vec::new(),
            session: Some(test_thread_session(
                thread_id,
                test_path_buf("/home/user/project"),
            )),
            turns: vec![
                Turn {
                    id: "turn-1".to_string(),
                    client_turn_id: None,
                    root_turn_id: None,
                    items_view: codex_app_server_protocol::TurnItemsView::Full,
                    token_usage: None,
                    items: vec![ThreadItem::untimed(ThreadItemPayload::UserMessage {
                        id: "user-1".to_string(),
                        client_id: None,
                        content: vec![AppServerUserInput::Text {
                            text: "first prompt".to_string(),
                            text_elements: Vec::new(),
                        }],
                    })],
                    status: TurnStatus::Completed,
                    error: None,
                    started_at: None,
                    completed_at: None,
                    duration_ms: None,
                },
                Turn {
                    id: "turn-2".to_string(),
                    client_turn_id: None,
                    root_turn_id: None,
                    items_view: codex_app_server_protocol::TurnItemsView::Full,
                    token_usage: None,
                    items: vec![
                        ThreadItem::untimed(ThreadItemPayload::UserMessage {
                            id: "user-2".to_string(),
                            client_id: None,
                            content: vec![AppServerUserInput::Text {
                                text: "third prompt".to_string(),
                                text_elements: Vec::new(),
                            }],
                        }),
                        ThreadItem::untimed(ThreadItemPayload::AgentMessage {
                            file_environment: None,
                            moderation: None,
                            id: "assistant-2".to_string(),
                            text: "done".to_string(),
                            phase: None,
                            memory_citation: None,
                            delivery: None,
                            questions: None,
                            intelligent_ui: None,
                        }),
                    ],
                    status: TurnStatus::Completed,
                    error: None,
                    started_at: None,
                    completed_at: None,
                    duration_ms: None,
                },
            ],
            events: Vec::new(),
            active_reasoning_item: None,
            reasoning_state: Default::default(),
            latest_turn_id: None,
            input_state: None,
        },
        /*resume_restored_queue*/ false,
    );

    while let Ok(event) = app_event_rx.try_recv() {
        if let AppEvent::InsertHistoryCell(cell) = event {
            let cell: Arc<dyn HistoryCell> = cell.into();
            app.transcript_cells.push(cell);
        }
    }

    let user_messages: Vec<String> = app
        .transcript_cells
        .iter()
        .filter_map(|cell| {
            cell.as_any()
                .downcast_ref::<UserHistoryCell>()
                .map(|cell| cell.message.clone())
        })
        .collect();
    assert_eq!(
        user_messages,
        vec!["first prompt".to_string(), "third prompt".to_string()]
    );
}

#[tokio::test]
async fn replace_chat_widget_reseeds_collab_agent_metadata_for_replay() {
    let (mut app, mut app_event_rx, _op_rx) = make_test_app_with_channels().await;
    let receiver_thread_id =
        ThreadId::from_string("019cff70-2599-75e2-af72-b958ce5dc1cc").expect("valid thread");
    app.threads.agent_navigation.upsert(
        receiver_thread_id,
        Some("Robie".to_string()),
        Some("observer".to_string()),
        /*is_closed*/ false,
    );

    let replacement = ChatWidget::new_with_app_event(ChatWidgetInit {
        requires_openai_auth: true,
        local_settings: app.local_settings.clone(),
        config: app.config.clone(),
        frame_requester: crate::tui::FrameRequester::test_dummy(),
        app_event_tx: app.app_event_tx.clone(),
        workspace_command_runner: None,
        initial_user_message: None,
        enhanced_keys_supported: app.enhanced_keys_supported,
        has_chatgpt_account: app.chat_widget.has_chatgpt_account(),
        has_codex_backend_auth: app.chat_widget.has_codex_backend_auth(),
        model_catalog: app.model_catalog.clone(),
        feedback: app.feedback.clone(),
        is_first_run: false,
        status_account_display: app.chat_widget.status_account_display().cloned(),
        initial_plan_type: app.chat_widget.current_plan_type(),
        model: Some(app.chat_widget.current_model().to_string()),
        startup_tooltip_override: None,
        status_line_invalid_items_warned: app.status_line_invalid_items_warned.clone(),
        terminal_title_invalid_items_warned: app.terminal_title_invalid_items_warned.clone(),
        session_telemetry: app.session_telemetry.clone(),
    });
    app.replace_chat_widget(replacement);

    app.replay_thread_snapshot(
        ThreadEventSnapshot {
            output_tps: None,
            inferred_session: false,
            delegated_turns: Vec::new(),
            session: None,
            turns: Vec::new(),
            events: vec![ThreadBufferedEvent::Notification(Box::new(
                ServerNotification::ItemStarted(
                    codex_app_server_protocol::ItemStartedNotification::new(
                        "thread-1".to_string(),
                        "turn-1".to_string(),
                        ThreadItemPayload::CollabAgentToolCall {
                            id: "wait-1".to_string(),
                            tool: codex_app_server_protocol::CollabAgentTool::Wait,
                            status:
                                codex_app_server_protocol::CollabAgentToolCallStatus::InProgress,
                            sender_thread_id: ThreadId::new().to_string(),
                            receiver_thread_ids: vec![receiver_thread_id.to_string()],
                            prompt: None,
                            model: None,
                            reasoning_effort: None,
                            agents_states: HashMap::new(),
                        },
                        /*started_at_ms*/ 0,
                    ),
                ),
            ))],
            active_reasoning_item: None,
            reasoning_state: Default::default(),
            latest_turn_id: None,
            input_state: None,
        },
        /*resume_restored_queue*/ false,
    );

    let mut saw_named_wait = false;
    while let Ok(event) = app_event_rx.try_recv() {
        if let AppEvent::InsertHistoryCell(cell) = event {
            let transcript = lines_to_single_string(&cell.transcript_lines(/*width*/ 80));
            saw_named_wait |= transcript.contains("Robie [observer]");
        }
    }

    assert!(
        saw_named_wait,
        "expected replayed wait item to keep agent name"
    );
}

#[tokio::test]
async fn refreshed_snapshot_session_persists_resumed_turns() {
    let mut app = make_test_app().await;
    let thread_id = ThreadId::new();
    let initial_session = test_thread_session(thread_id, test_path_buf("/tmp/original"));
    app.threads.thread_event_channels.insert(
        thread_id,
        ThreadEventChannel::new_with_session(
            /*capacity*/ 4,
            initial_session.clone(),
            Vec::new(),
        ),
    );

    let resumed_turns = vec![test_turn(
        "turn-1",
        TurnStatus::Completed,
        vec![ThreadItemPayload::UserMessage {
            id: "user-1".to_string(),
            client_id: None,
            content: vec![AppServerUserInput::Text {
                text: "restored prompt".to_string(),
                text_elements: Vec::new(),
            }],
        }],
    )];
    let resumed_session = ThreadSessionState {
        cwd: test_path_buf("/tmp/refreshed").abs().into(),
        runtime_workspace_roots: Vec::new(),
        instruction_source_paths: Vec::new(),
        ..initial_session.clone()
    };
    let store = Arc::clone(&app.threads.thread_event_channels[&thread_id].store);
    let mut history = store.lock().await;
    app.apply_refreshed_snapshot_thread(
        thread_id,
        AppServerStartedThread {
            session: resumed_session.clone(),
            turns: resumed_turns.clone(),
            blocks_direct_input: true,
            task_tools_available: false,
        },
        &mut history,
    );
    let snapshot = history.history_snapshot();
    drop(history);

    assert!(app.threads.agent_navigation.is_parent_owned(thread_id));
    assert_eq!(snapshot.session, Some(resumed_session.clone()));
    assert_eq!(snapshot.turns, resumed_turns);

    let store = app
        .threads
        .thread_event_channels
        .get(&thread_id)
        .expect("thread channel")
        .store
        .lock()
        .await;
    let store_snapshot = store.snapshot();
    assert_eq!(store_snapshot.session, Some(resumed_session));
    assert_eq!(store_snapshot.turns, snapshot.turns);
    assert_eq!(
        store.recap_progress(),
        recap::RecapProgress {
            completed_turns: 1,
            last_recapped_turn_count: None,
        }
    );
}

#[tokio::test]
async fn new_session_requests_shutdown_for_previous_conversation() {
    Box::pin(async {
        let (mut app, mut app_event_rx, mut op_rx) = Box::pin(make_test_app_with_channels()).await;

        let thread_id = ThreadId::new();
        let event = crate::session_state::ThreadSessionState {
            system1_enabled: false,
            system1_revision: 0,
            system1_error: None,
            system1_failure_episode: 0,
            agent_role: None,
            thread_source: None,
            read_only_history: false,
            thread_settings_confirmed: true,
            confirmed_permissions: None,
            default_environment_cwd: None,
            daybreak_enabled: false,
            environment_host: crate::thread_environment_host::ThreadEnvironmentHost::Local,
            thread_id,
            forked_from_id: None,
            fork_parent_title: None,
            thread_name: None,
            model: "gpt-test".to_string(),
            model_provider_id: "test-provider".to_string(),
            service_tier: None,
            approval_policy: AskForApproval::Never,
            approvals_reviewer: ApprovalsReviewer::User,
            permission_profile: PermissionProfile::read_only(),
            active_permission_profile: None,
            cwd: test_path_buf("/home/user/project").abs().into(),
            runtime_workspace_roots: Vec::new(),
            instruction_source_paths: Vec::new(),
            reasoning_effort: None,
            collaboration_mode: None,
            message_history: None,
            network_proxy: None,
            rollout_path: Some(PathBuf::new()),
        };

        app.configure_test_session(event);

        while app_event_rx.try_recv().is_ok() {}
        while op_rx.try_recv().is_ok() {}

        let mut app_server = Box::pin(crate::start_embedded_app_server_for_picker(
            app.chat_widget.config_ref(),
        ))
        .await
        .expect("embedded app server");
        Box::pin(app.shutdown_current_thread(&mut app_server)).await;

        assert!(
            op_rx.try_recv().is_err(),
            "shutdown should not submit Op::Shutdown"
        );
    })
    .await;
}

#[tokio::test]
async fn shutdown_first_exit_returns_immediate_exit_when_shutdown_submit_fails() {
    let mut app = make_test_app().await;
    let thread_id = ThreadId::new();
    app.bind_thread_view(Some(thread_id));

    let mut app_server = Box::pin(crate::start_embedded_app_server_for_picker(
        app.chat_widget.config_ref(),
    ))
    .await
    .expect("embedded app server");
    let control = Box::pin(app.handle_exit_mode(&mut app_server, ExitMode::ShutdownFirst)).await;

    assert_eq!(app.pending_shutdown_exit_thread_id, None);
    assert!(matches!(
        control,
        AppRunControl::Exit(ExitReason::UserRequested)
    ));
}

#[tokio::test]
async fn shutdown_first_exit_uses_app_server_shutdown_without_submitting_op() {
    let (mut app, _app_event_rx, mut op_rx) = Box::pin(make_test_app_with_channels()).await;
    let thread_id = ThreadId::new();
    app.bind_thread_view(Some(thread_id));

    let mut app_server = Box::pin(crate::start_embedded_app_server_for_picker(
        app.chat_widget.config_ref(),
    ))
    .await
    .expect("embedded app server");
    let control = Box::pin(app.handle_exit_mode(&mut app_server, ExitMode::ShutdownFirst)).await;

    assert_eq!(app.pending_shutdown_exit_thread_id, None);
    assert!(matches!(
        control,
        AppRunControl::Exit(ExitReason::UserRequested)
    ));
    assert!(
        op_rx.try_recv().is_err(),
        "shutdown should not submit Op::Shutdown"
    );
}

#[tokio::test]
async fn interrupt_without_active_turn_is_treated_as_handled() {
    Box::pin(async {
        let mut app = make_test_app().await;
        let mut app_server = Box::pin(crate::start_embedded_app_server_for_picker(
            app.chat_widget.config_ref(),
        ))
        .await
        .expect("embedded app server");
        let started = app_server
            .start_thread(app.chat_widget.config_ref())
            .await
            .expect("thread/start should succeed");
        let thread_id = started.session.thread_id;
        app.enqueue_primary_thread_session(started.session, started.turns)
            .await
            .expect("primary thread should be registered");
        app.backtrack.primed = true;
        let op = AppCommand::interrupt();

        let handled = Box::pin(app.try_submit_active_thread_op_via_app_server(
            &mut app_server,
            thread_id,
            &op,
        ))
        .await
        .expect("interrupt submission should not fail");

        assert_eq!(handled, true);
        assert!(!app.backtrack.primed);
    })
    .await;
}

#[tokio::test]
async fn override_turn_context_sends_thread_settings_update() {
    Box::pin(async {
        let mut app = make_test_app().await;
        let mut app_server =
            crate::start_embedded_app_server_for_picker(app.chat_widget.config_ref())
                .await
                .expect("embedded app server");
        app.app_server_backend_id = Some(app_server.backend_id());
        app.backend_registry.connect(&app_server);
        let started = app_server
            .start_thread(app.chat_widget.config_ref())
            .await
            .expect("thread/start should succeed");
        let thread_id = started.session.thread_id;
        let initial_model = started.session.model.clone();
        let initial_effort = started.session.reasoning_effort.clone();
        app.enqueue_primary_thread_session(started.session, started.turns)
            .await
            .expect("primary thread should be registered");
        let service_tier = ServiceTier::Fast.request_value();
        let collaboration_mode = CollaborationMode {
            mode: ModeKind::Plan,
            settings: Settings {
                model: "gpt-5.4".to_string(),
                reasoning_effort: Some(ReasoningEffortConfig::High),
                developer_instructions: None,
            },
        };
        let op = AppCommand::override_turn_context(
            /*cwd*/ None,
            Some(AskForApproval::OnRequest),
            Some(ApprovalsReviewer::AutoReview),
            /*permission_profile*/ None,
            Some(ActivePermissionProfile::new(
                codex_protocol::models::BUILT_IN_PERMISSION_PROFILE_WORKSPACE,
            )),
            Some("gpt-5.4".to_string()),
            Some(Some(ReasoningEffortConfig::High)),
            /*summary*/ None,
            Some(Some(service_tier.to_string())),
            Some(collaboration_mode.clone()),
        );

        let handled = app
            .try_submit_active_thread_op_via_app_server(&mut app_server, thread_id, &op)
            .await
            .expect("settings update submission should not fail");

        assert_eq!(handled, true);
        assert_eq!(
            app.root_session().await.expect("primary session").model,
            initial_model,
            "thread/settings/update response is only an ack; cached state changes on notification"
        );

        let notification = next_thread_settings_updated(&mut app_server, thread_id).await;
        assert_eq!(notification.thread_settings.model, "gpt-5.4");
        assert_eq!(
            notification.thread_settings.effort,
            Some(ReasoningEffortConfig::High)
        );
        assert_eq!(
            notification.thread_settings.service_tier.as_deref(),
            Some(service_tier)
        );
        assert_eq!(
            notification.thread_settings.approval_policy,
            AskForApproval::OnRequest
        );
        assert_eq!(
            notification.thread_settings.approvals_reviewer.to_core(),
            ApprovalsReviewer::AutoReview
        );
        let notified_mode = &notification.thread_settings.collaboration_mode;
        assert_eq!(notified_mode.mode, collaboration_mode.mode);
        assert_eq!(
            notified_mode.settings.model,
            collaboration_mode.settings.model
        );
        assert_eq!(
            notified_mode.settings.reasoning_effort,
            collaboration_mode.settings.reasoning_effort
        );

        app.handle_app_server_event(
            &app_server,
            codex_app_server_client::AppServerEvent::ServerNotification(Box::new(
                ServerNotification::ThreadSettingsUpdated(notification),
            )),
        )
        .await;
        let updated_session = app
            .root_session()
            .await
            .expect("primary session should be updated from notification");
        assert_eq!(updated_session.model, initial_model);
        assert_eq!(updated_session.reasoning_effort, initial_effort);
        let updated_mode = updated_session
            .collaboration_mode
            .as_deref()
            .expect("collaboration mode should be cached");
        assert_eq!(updated_mode.mode, collaboration_mode.mode);
        assert_eq!(
            updated_mode.settings.model,
            collaboration_mode.settings.model
        );
        assert_eq!(
            updated_mode.settings.reasoning_effort,
            collaboration_mode.settings.reasoning_effort
        );
        assert_eq!(updated_session.service_tier.as_deref(), Some(service_tier));
        assert_eq!(updated_session.approval_policy, AskForApproval::OnRequest);
        assert_eq!(
            updated_session.approvals_reviewer,
            ApprovalsReviewer::AutoReview
        );
        assert_eq!(
            updated_session
                .active_permission_profile
                .as_ref()
                .expect("active profile")
                .id,
            codex_protocol::models::BUILT_IN_PERMISSION_PROFILE_WORKSPACE
        );
    })
    .await;
}

#[tokio::test]
async fn changing_cyber_model_reasoning_preserves_selected_permissions() {
    Box::pin(async {
        let mut app = make_test_app().await;
        let model_name = app.chat_widget.current_model().to_string();
        let mut model = app
            .model_catalog
            .try_list_models()
            .expect("model catalog")
            .into_iter()
            .find(|model| model.model == model_name)
            .expect("current model");
        model.model_specialty = Some(MODEL_SPECIALTY_CYBER.to_string());
        app.model_catalog = Arc::new(ModelCatalog::new(
            vec![model],
            Some(app.config.model_provider_id.clone()),
        ));

        assert!(
            app.apply_permission_profile_selection(PermissionProfileSelection {
                profile_id: codex_protocol::models::BUILT_IN_PERMISSION_PROFILE_READ_ONLY
                    .to_string(),
                approval_policy: Some(AskForApproval::OnRequest),
                approvals_reviewer: Some(ApprovalsReviewer::User),
                display_label: "Read Only".to_string(),
            })
            .await
        );

        let mut app_server =
            crate::start_embedded_app_server_for_picker(app.chat_widget.config_ref())
                .await
                .expect("embedded app server");
        let started = app_server
            .start_thread(app.chat_widget.config_ref())
            .await
            .expect("thread/start should succeed");
        let thread_id = started.session.thread_id;
        app.enqueue_primary_thread_session(started.session, started.turns)
            .await
            .expect("primary thread should be registered");

        let mut tui = crate::tui::test_support::make_test_tui().expect("test tui");
        for (effort, session_only) in [
            (ReasoningEffortConfig::High, false),
            (ReasoningEffortConfig::Medium, true),
            (ReasoningEffortConfig::Ultra, false),
            (ReasoningEffortConfig::High, true),
            (ReasoningEffortConfig::Ultra, true),
        ] {
            app.chat_widget.set_model(&model_name);
            if session_only {
                app.chat_widget.set_model("different-base-model");
                let default_mode = app.chat_widget.current_collaboration_mode().clone();
                app.chat_widget
                    .set_feature_enabled(Feature::CollaborationModes, /*enabled*/ true);
                app.chat_widget
                    .set_collaboration_mask(CollaborationModeMask {
                        name: "Plan".to_string(),
                        mode: Some(ModeKind::Plan),
                        model: Some(model_name.clone()),
                        reasoning_effort: Some(Some(effort.clone())),
                        developer_instructions: None,
                    });
                app.handle_event(
                    &mut tui,
                    &mut app_server,
                    AppEvent::SelectSessionModel {
                        model: model_name.clone(),
                        effort: Some(effort.clone()),
                        service_tier: None,
                    },
                )
                .await
                .expect("session-only reasoning selection should succeed");
                assert_eq!(app.chat_widget.current_collaboration_mode(), &default_mode);
            } else if effort == ReasoningEffortConfig::Ultra {
                app.chat_widget
                    .set_feature_enabled(Feature::CollaborationModes, /*enabled*/ true);
                app.chat_widget
                    .set_collaboration_mask(CollaborationModeMask {
                        name: "Plan".to_string(),
                        mode: Some(ModeKind::Plan),
                        model: Some(model_name.clone()),
                        reasoning_effort: Some(Some(effort.clone())),
                        developer_instructions: None,
                    });
                app.handle_event(
                    &mut tui,
                    &mut app_server,
                    AppEvent::ApplyAdvancedReasoning {
                        model: model_name.clone(),
                        effort: effort.clone(),
                    },
                )
                .await
                .expect("advanced reasoning selection should succeed");
            } else {
                app.handle_event(
                    &mut tui,
                    &mut app_server,
                    AppEvent::UpdateModel(model_name.clone()),
                )
                .await
                .expect("same-model selection should succeed");
                app.handle_event(
                    &mut tui,
                    &mut app_server,
                    AppEvent::UpdateReasoningEffort(Some(effort.clone())),
                )
                .await
                .expect("reasoning selection should succeed");
            }

            let settings = next_thread_settings_updated(&mut app_server, thread_id)
                .await
                .thread_settings;
            assert_eq!(settings.effort, Some(effort));
            assert_eq!(settings.approval_policy, AskForApproval::OnRequest);
            assert_eq!(
                settings.approvals_reviewer.to_core(),
                ApprovalsReviewer::User
            );
            assert_eq!(
                settings
                    .active_permission_profile
                    .expect("active permission profile")
                    .id,
                codex_protocol::models::BUILT_IN_PERMISSION_PROFILE_READ_ONLY
            );
            assert_eq!(
                settings.collaboration_mode.mode,
                app.chat_widget.effective_collaboration_mode().mode
            );
            assert_eq!(settings.collaboration_mode.settings.model, model_name);
        }
    })
    .await;
}

#[tokio::test]
async fn selecting_cyber_model_respects_auto_review_requirements() {
    Box::pin(async {
        let (mut app, mut app_event_rx, _op_rx) = make_test_app_with_channels().await;
        let requirements_toml = codex_config::ConfigRequirementsToml {
            allowed_approval_policies: Some(vec![AskForApproval::UnlessTrusted.to_core()]),
            ..Default::default()
        };
        let mut requirements_with_sources = codex_config::ConfigRequirementsWithSources::default();
        requirements_with_sources.merge_unset_fields(
            codex_config::RequirementSource::Unknown,
            requirements_toml.clone(),
        );
        let requirements = codex_config::ConfigRequirements::try_from(requirements_with_sources)
            .expect("reviewer requirements");
        app.config.config_layer_stack =
            codex_config::ConfigLayerStack::new(Vec::new(), requirements, requirements_toml)
                .expect("auto-review requirements stack");
        app.config
            .permissions
            .approval_policy
            .set(AskForApproval::UnlessTrusted.to_core())
            .expect("set approval policy");
        app.chat_widget
            .set_approval_policy(AskForApproval::UnlessTrusted);
        app.thread_views
            .current_mut()
            .chat_widget
            .sync_plugin_mentions_config(&app.config);

        let mut model = app
            .model_catalog
            .try_list_models()
            .expect("model catalog")
            .into_iter()
            .find(|model| model.model == "gpt-5.5")
            .expect("gpt-5.5 model");
        model.model_specialty = Some(MODEL_SPECIALTY_CYBER.to_string());
        app.model_catalog = Arc::new(ModelCatalog::new(
            vec![model],
            Some(app.config.model_provider_id.clone()),
        ));

        let mut app_server =
            crate::start_embedded_app_server_for_picker(app.chat_widget.config_ref())
                .await
                .expect("embedded app server");
        let started = app_server
            .start_thread(app.chat_widget.config_ref())
            .await
            .expect("thread/start should succeed");
        assert_eq!(
            started.session.approval_policy,
            AskForApproval::UnlessTrusted
        );
        let thread_id = started.session.thread_id;
        app.enqueue_primary_thread_session(started.session, started.turns)
            .await
            .expect("primary thread should be registered");

        let mut tui = crate::tui::test_support::make_test_tui().expect("test tui");
        app.handle_event(
            &mut tui,
            &mut app_server,
            AppEvent::UpdateModel("gpt-5.5".to_string()),
        )
        .await
        .expect("model selection should succeed");

        let notification = next_thread_settings_updated(&mut app_server, thread_id).await;
        assert_eq!(
            notification.thread_settings.approval_policy,
            AskForApproval::UnlessTrusted
        );
        assert_eq!(
            notification.thread_settings.approvals_reviewer.to_core(),
            ApprovalsReviewer::User
        );
    })
    .await;
}

#[tokio::test]
async fn thread_setting_update_params_sync_model_and_default_reasoning() {
    let mut app = make_test_app().await;
    let thread_id = ThreadId::new();
    app.bind_thread_view(Some(thread_id));

    app.chat_widget.set_model("gpt-5.4");
    let params = app
        .active_thread_model_setting_update_params("gpt-5.4".to_string())
        .expect("active thread should produce update params");

    assert_eq!(params.thread_id, thread_id.to_string());
    assert_eq!(params.model, Some("gpt-5.4".to_string()));
    assert_eq!(
        params
            .collaboration_mode
            .as_ref()
            .expect("collaboration mode should sync with model")
            .settings
            .model,
        "gpt-5.4"
    );

    app.chat_widget
        .set_reasoning_effort(Some(ReasoningEffortConfig::Low));
    app.chat_widget
        .set_collaboration_mask(CollaborationModeMask {
            name: "Plan".to_string(),
            mode: Some(ModeKind::Plan),
            model: Some("gpt-plan".to_string()),
            reasoning_effort: Some(Some(ReasoningEffortConfig::Medium)),
            developer_instructions: None,
        });
    app.on_update_reasoning_effort(Some(ReasoningEffortConfig::High));

    let params = app
        .active_thread_reasoning_setting_update_params(Some(ReasoningEffortConfig::High))
        .expect("active thread should produce update params");

    assert_eq!(params.thread_id, thread_id.to_string());
    assert_eq!(params.effort, Some(ReasoningEffortConfig::High));
    let collaboration_mode = params
        .collaboration_mode
        .expect("collaboration mode should sync with reasoning");
    assert_eq!(collaboration_mode.mode, ModeKind::Default);
    assert_eq!(
        collaboration_mode.settings.reasoning_effort,
        Some(ReasoningEffortConfig::High)
    );
}

#[tokio::test]
async fn inactive_thread_settings_notification_updates_cached_collaboration_mode() {
    let mut app = make_test_app().await;
    let primary_thread_id = ThreadId::new();
    let inactive_thread_id = ThreadId::new();
    let primary_session = test_thread_session(primary_thread_id, test_path_buf("/tmp/main"));
    let inactive_session = test_thread_session(inactive_thread_id, test_path_buf("/tmp/inactive"));
    let collaboration_mode = CollaborationMode {
        mode: ModeKind::Plan,
        settings: Settings {
            model: "gpt-plan".to_string(),
            reasoning_effort: Some(ReasoningEffortConfig::High),
            developer_instructions: Some("draft a plan first".to_string()),
        },
    };

    app.primary_thread_id = Some(primary_thread_id);
    app.bind_thread_view(Some(primary_thread_id));
    app.threads.thread_event_channels.insert(
        primary_thread_id,
        ThreadEventChannel::new_with_session(
            THREAD_EVENT_CHANNEL_CAPACITY,
            primary_session,
            Vec::new(),
        ),
    );
    app.threads.thread_event_channels.insert(
        inactive_thread_id,
        ThreadEventChannel::new_with_session(
            THREAD_EVENT_CHANNEL_CAPACITY,
            inactive_session,
            Vec::new(),
        ),
    );

    let notification = ThreadSettingsUpdatedNotification {
        thread_id: inactive_thread_id.to_string(),
        thread_settings: ThreadSettings {
            system1_enabled: true,
            system1_revision: 1,
            system1_error: Some(codex_protocol::protocol::System1Error::Timeout),
            system1_failure_episode: 1,
            disabled_plugin_ids: Vec::new(),
            environments: None,
            cwd: test_absolute_path("/tmp/thread-settings").into(),
            approval_policy: AskForApproval::OnRequest,
            approvals_reviewer: codex_app_server_protocol::ApprovalsReviewer::AutoReview,
            sandbox_policy: codex_app_server_protocol::SandboxPolicy::ReadOnly {
                network_access: false,
            },
            active_permission_profile: Some(
                codex_app_server_protocol::ActivePermissionProfile::read_only(),
            ),
            model: "gpt-plan".to_string(),
            model_provider: "openai".to_string(),
            service_tier: None,
            effort: collaboration_mode.settings.reasoning_effort.clone(),
            summary: None,
            collaboration_mode: collaboration_mode.clone(),
            multi_agent_mode: Default::default(),
            personality: None,
        },
    };
    app.enqueue_thread_notification(
        inactive_thread_id,
        ServerNotification::ThreadSettingsUpdated(notification),
    )
    .await
    .expect("settings notification should be cached");

    let cached_session = app
        .threads
        .thread_event_channels
        .get(&inactive_thread_id)
        .expect("inactive thread channel")
        .store
        .lock()
        .await
        .session
        .clone()
        .expect("inactive session should remain cached");
    assert_eq!(cached_session.model, "gpt-test");
    assert!(cached_session.system1_enabled);
    assert_eq!(
        cached_session.system1_error,
        Some(codex_protocol::protocol::System1Error::Timeout)
    );
    assert_eq!(cached_session.system1_failure_episode, 1);
    assert!(!app.chat_widget.system1_enabled());
    assert_eq!(
        cached_session.collaboration_mode.as_deref(),
        Some(&collaboration_mode)
    );

    app.chat_widget.handle_thread_session(cached_session);
    assert!(app.chat_widget.system1_enabled());
    assert_eq!(
        app.chat_widget.active_collaboration_mode_kind(),
        ModeKind::Plan
    );
    assert_eq!(app.chat_widget.current_model(), "gpt-plan");
    assert_eq!(
        app.chat_widget.current_collaboration_mode().model(),
        "gpt-test"
    );
    assert_eq!(
        app.chat_widget.current_reasoning_effort(),
        Some(ReasoningEffortConfig::High)
    );
}

#[tokio::test]
async fn clear_only_ui_reset_preserves_chat_session_state() {
    let mut app = make_test_app().await;
    let thread_id = ThreadId::new();
    app.chat_widget
        .handle_thread_session(crate::session_state::ThreadSessionState {
            system1_enabled: false,
            system1_revision: 0,
            system1_error: None,
            system1_failure_episode: 0,
            agent_role: None,
            thread_source: None,
            read_only_history: false,
            thread_settings_confirmed: true,
            confirmed_permissions: None,
            default_environment_cwd: None,
            daybreak_enabled: false,
            environment_host: crate::thread_environment_host::ThreadEnvironmentHost::Local,
            thread_id,
            forked_from_id: None,
            fork_parent_title: None,
            thread_name: Some("keep me".to_string()),
            model: "gpt-test".to_string(),
            model_provider_id: "test-provider".to_string(),
            service_tier: None,
            approval_policy: AskForApproval::Never,
            approvals_reviewer: ApprovalsReviewer::User,
            permission_profile: PermissionProfile::read_only(),
            active_permission_profile: None,
            cwd: test_path_buf("/tmp/project").abs().into(),
            runtime_workspace_roots: Vec::new(),
            instruction_source_paths: Vec::new(),
            reasoning_effort: None,
            collaboration_mode: None,
            message_history: None,
            network_proxy: None,
            rollout_path: Some(PathBuf::new()),
        });
    app.chat_widget
        .apply_external_edit("draft prompt".to_string());
    app.transcript_cells = vec![Arc::new(UserHistoryCell {
        presentation: Default::default(),
        message: "old message".to_string(),
        text_elements: Vec::new(),
        local_image_paths: Vec::new(),
        remote_image_urls: Vec::new(),
    }) as Arc<dyn HistoryCell>];
    app.overlay = Some(Overlay::new_transcript(
        app.transcript_cells.clone(),
        crate::keymap::RuntimeKeymap::defaults().pager.clone(),
        /*copy_on_select*/ false,
        /*mouse_scroll_speed*/ 1.0,
        /*bidi_layout*/ false,
    ));
    app.deferred_history_lines = vec![Line::from("stale buffered line").into()];
    app.has_emitted_history_lines = true;
    app.backtrack.primed = true;
    app.backtrack.overlay_preview_active = true;
    app.backtrack.nth_user_message = 0;
    app.backtrack_render_pending = true;

    app.reset_app_ui_state_after_clear();

    assert!(app.overlay.is_none());
    assert!(app.transcript_cells.is_empty());
    assert!(app.deferred_history_lines.is_empty());
    assert!(!app.has_emitted_history_lines);
    assert!(!app.backtrack.primed);
    assert!(!app.backtrack.overlay_preview_active);
    assert!(!app.backtrack_render_pending);
    assert_eq!(app.chat_widget.thread_id(), Some(thread_id));
    assert_eq!(app.chat_widget.composer_text_with_pending(), "draft prompt");
}

#[tokio::test]
async fn clear_only_ui_reset_allows_active_skill_warning_to_render_again() {
    let mut app = make_test_app().await;
    let error = SkillErrorInfo {
        path: test_path_buf("/tmp/project/.codex/skills/abc/SKILL.md"),
        message: "invalid description".to_string(),
    };

    assert_eq!(
        app.skill_load_warnings
            .newly_active_errors(std::slice::from_ref(&error)),
        vec![error.clone()]
    );
    assert_eq!(
        app.skill_load_warnings
            .newly_active_errors(std::slice::from_ref(&error)),
        Vec::<SkillErrorInfo>::new()
    );

    app.reset_app_ui_state_after_clear();

    assert_eq!(
        app.skill_load_warnings
            .newly_active_errors(std::slice::from_ref(&error)),
        vec![error]
    );
}

#[tokio::test]
async fn backtrack_esc_does_not_steal_empty_vim_insert_escape() {
    let mut app = make_test_app().await;
    let esc = crossterm::event::KeyEvent::new(crossterm::event::KeyCode::Esc, KeyModifiers::NONE);

    assert!(app.chat_widget.composer_is_empty());
    assert!(app.should_handle_backtrack_esc(esc));

    app.chat_widget.toggle_vim_mode_and_notify();
    assert!(app.should_handle_backtrack_esc(esc));

    app.chat_widget
        .handle_key_event(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Char('i'),
            KeyModifiers::NONE,
        ));
    assert!(app.chat_widget.should_handle_vim_insert_escape(esc));
    assert!(!app.should_handle_backtrack_esc(esc));

    app.chat_widget.handle_key_event(esc);

    assert!(!app.backtrack.primed);
    assert!(!app.chat_widget.should_handle_vim_insert_escape(esc));
    assert!(app.should_handle_backtrack_esc(esc));
}

#[tokio::test]
async fn side_conversations_reject_backtrack_esc_without_stealing_vim_insert_escape() {
    let mut app = make_test_app().await;
    let esc = crossterm::event::KeyEvent::new(crossterm::event::KeyCode::Esc, KeyModifiers::NONE);

    app.chat_widget
        .set_side_conversation_active(/*active*/ true);
    assert!(app.chat_widget.composer_is_empty());
    assert!(!app.should_handle_backtrack_esc(esc));
    assert!(app.should_reject_side_backtrack_esc(esc));

    app.chat_widget.toggle_vim_mode_and_notify();
    app.chat_widget
        .handle_key_event(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Char('i'),
            KeyModifiers::NONE,
        ));

    assert!(app.chat_widget.should_handle_vim_insert_escape(esc));
    assert!(!app.should_handle_backtrack_esc(esc));
    assert!(!app.should_reject_side_backtrack_esc(esc));
}

#[tokio::test]
async fn side_backtrack_rejection_reports_unavailable_message_snapshot() {
    let (mut app, mut app_event_rx, _op_rx) = make_test_app_with_channels().await;
    app.backtrack.primed = true;

    app.reject_side_backtrack_esc();

    assert!(!app.backtrack.primed);
    let cell = match app_event_rx.try_recv() {
        Ok(AppEvent::InsertHistoryCell(cell)) => cell,
        other => panic!("expected InsertHistoryCell event, got {other:?}"),
    };
    let rendered = cell
        .display_lines(/*width*/ 80)
        .into_iter()
        .map(|line| line.to_string())
        .collect::<Vec<_>>()
        .join("\n");
    assert_app_snapshot!(
        "side_backtrack_rejection_reports_unavailable_message",
        rendered
    );
}
async fn start_config_write_test_app_server(app: &App) -> Result<AppServerSession> {
    Box::pin(crate::start_embedded_app_server_for_picker(&app.config)).await
}

#[path = "tests/active_reconnect_tests.rs"]
mod active_reconnect;

#[cfg(unix)]
#[path = "tests/navigation_reconnect_tests.rs"]
mod navigation_reconnect;

#[path = "tests/backend_event_tests.rs"]
mod backend_event_tests;

#[tokio::test]
async fn open_agent_picker_selects_path_backed_agent() -> Result<()> {
    let (mut app, mut app_event_rx, _op_rx) = Box::pin(make_test_app_with_channels()).await;
    let mut app_server = Box::pin(crate::start_embedded_app_server_for_picker(
        app.chat_widget.config_ref(),
    ))
    .await
    .expect("embedded app server");
    let thread_id =
        ThreadId::from_string("00000000-0000-0000-0000-000000000123").expect("valid thread id");
    let main = ThreadId::from_u128(/*value*/ 1);
    let waiting = ThreadId::from_u128(/*value*/ 2);
    app.enqueue_primary_thread_session(
        test_thread_session(main, test_path_buf("/tmp/project")),
        Vec::new(),
    )
    .await?;
    app.enqueue_thread_request(waiting, mcp_approval_request(waiting, "turn", "call"))
        .await?;
    app.threads
        .thread_event_channels
        .insert(thread_id, ThreadEventChannel::new(/*capacity*/ 1));
    app.threads
        .agent_navigation
        .record_sub_agent_activity(SubAgentActivityDisplay {
            thread_id,
            agent_path: "/root/worker".to_string(),
            is_running_hint: true,
        });

    Box::pin(app.open_agent_picker(&mut app_server)).await;

    // The second request arrives while the picker is open.
    let request = mcp_approval_request(thread_id, "turn", "worker-call");
    app.threads.thread_event_channels[&thread_id]
        .store
        .lock()
        .await
        .push_request(request);
    app.refresh_pending_thread_approvals().await;
    assert_eq!(
        app.chat_widget.pending_thread_approvals(),
        &["Agent (000000000002)", "/root/worker"]
    );

    // The first request gains its path without another approval event.
    app.cache_collab_receiver_threads_for_notification(&ServerNotification::ItemStarted(
        ItemStartedNotification::new(
            main.to_string(),
            "turn-1".to_string(),
            ThreadItemPayload::SubAgentActivity {
                id: "activity".to_string(),
                kind: codex_app_server_protocol::SubAgentActivityKind::Started,
                agent_thread_id: waiting.to_string(),
                agent_path: "/root/review".to_string(),
                model: None,
                reasoning_effort: None,
            },
            /*started_at_ms*/ 0,
        ),
    ));
    assert_eq!(
        app.chat_widget.pending_thread_approvals(),
        &["/root/review", "/root/worker"]
    );

    assert_app_snapshot!(
        "path_backed_agent_picker",
        render_bottom_popup(&app.chat_widget, /*width*/ 80)
    );
    app.chat_widget
        .handle_key_event(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    app.enqueue_thread_notification(
        thread_id,
        turn_completed_notification(thread_id, "turn", TurnStatus::Completed),
    )
    .await?;
    assert_eq!(
        app.chat_widget
            .selected_index_for_present_view(agent_picker::AGENT_PICKER_VIEW_ID),
        Some(2)
    );
    while app_event_rx.try_recv().is_ok() {}
    app.chat_widget
        .handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert_matches!(
        app_event_rx.try_recv(),
        Ok(AppEvent::SelectAgentThread(selected_thread_id)) if selected_thread_id == thread_id
    );
    Ok(())
}

#[tokio::test]
async fn closed_side_cleanup_removes_local_state_and_ignores_late_events() -> Result<()> {
    let (mut app, _events, _ops) = make_test_app_with_channels().await;
    let app_server =
        crate::start_embedded_app_server_for_picker(app.chat_widget.config_ref()).await?;
    let parent_thread_id = ThreadId::new();
    let side_thread_id = ThreadId::new();
    app.bind_thread_view(Some(parent_thread_id));
    app.threads
        .side_threads
        .insert(side_thread_id, SideThreadState::new(parent_thread_id));
    app.threads
        .thread_event_channels
        .insert(side_thread_id, ThreadEventChannel::new(/*capacity*/ 4));
    app.threads.agent_navigation.upsert(
        side_thread_id,
        Some("Side".to_string()),
        Some("side".to_string()),
        /*is_closed*/ false,
    );
    app.backend_registry
        .observe(app_server.backend_id(), side_thread_id);
    let foreign_id = crate::backend_id::BackendId::new();
    let request_id = AppServerRequestId::Integer(123);
    app.threads.dynamic_tool_tasks.insert(
        (foreign_id, request_id.clone()),
        dynamic_tool_tasks::DynamicToolTask {
            source: side_thread_id.to_string(),
            deferred: None,
            generation: uuid::Uuid::new_v4(),
            reply: app_server
                .request_handle()
                .server_request_reply_handle(request_id.clone()),
            task: None,
        },
    );
    app.threads.dynamic_tool_tasks.insert(
        (app_server.backend_id(), AppServerRequestId::Integer(123)),
        dynamic_tool_tasks::DynamicToolTask {
            source: side_thread_id.to_string(),
            deferred: None,
            generation: uuid::Uuid::new_v4(),
            reply: app_server
                .request_handle()
                .server_request_reply_handle(AppServerRequestId::Integer(123)),
            task: Some(AbortOnDropHandle::new(tokio::spawn(std::future::pending()))),
        },
    );
    app.discard_closed_side_thread(side_thread_id).await;

    assert_eq!(
        app.threads
            .dynamic_tool_tasks
            .keys()
            .cloned()
            .collect::<Vec<_>>(),
        vec![(foreign_id, request_id)]
    );
    assert_eq!(app.active_thread_id(), Some(parent_thread_id));
    assert!(!app.threads.side_threads.contains_key(&side_thread_id));
    assert!(
        !app.threads
            .thread_event_channels
            .contains_key(&side_thread_id)
    );
    assert_eq!(app.threads.agent_navigation.get(&side_thread_id), None);
    assert!(app.threads.abandoned_side_threads.contains(&side_thread_id));

    app.enqueue_thread_notification(
        side_thread_id,
        agent_message_delta_notification(side_thread_id, "turn-1", "item-1", "late"),
    )
    .await?;
    assert!(
        !app.threads
            .thread_event_channels
            .contains_key(&side_thread_id)
    );

    app.handle_app_server_event(
        &app_server,
        codex_app_server_client::AppServerEvent::ServerRequest(Box::new(
            request_user_input_request(side_thread_id, "turn-1", "item-1"),
        )),
    )
    .await;
    let resolution = app
        .threads
        .pending_app_server_requests
        .take_resolution(
            &side_thread_id.to_string(),
            Op::UserInputAnswer {
                id: AppServerRequestId::String("item-1".into()),
                response: codex_app_server_protocol::ToolRequestUserInputResponse {
                    answers: Default::default(),
                },
            },
        )
        .expect("user-input resolution should serialize");
    assert_eq!(resolution, None);
    Ok(())
}

fn mcp_approval_request(thread_id: ThreadId, turn_id: &str, item_id: &str) -> ServerRequest {
    ServerRequest::McpServerElicitationRequest {
        request_id: AppServerRequestId::String(item_id.to_string()),
        params: McpServerElicitationRequestParams {
            environment_id: None,
            thread_id: thread_id.to_string(),
            turn_id: Some(turn_id.to_string()),
            server_name: "test-server".to_string(),
            request: McpServerElicitationRequest::Form {
                meta: None,
                message: format!("Confirm {item_id}"),
                requested_schema: codex_app_server_protocol::McpElicitationSchema {
                    schema_uri: None,
                    type_: codex_app_server_protocol::McpElicitationObjectType::Object,
                    properties: Default::default(),
                    required: None,
                },
            },
        },
    }
}
