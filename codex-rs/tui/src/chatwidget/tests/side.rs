use super::*;
use pretty_assertions::assert_eq;
use ratatui::Terminal;
use ratatui::backend::TestBackend;

#[tokio::test]
async fn suppressed_interrupted_turn_notice_skips_history_warning() {
    let (mut chat, mut rx, _op_rx) = make_chatwidget_manual(/*model_override*/ None).await;
    chat.thread_id = Some(ThreadId::new());
    chat.set_interrupted_turn_notice_mode(InterruptedTurnNoticeMode::Suppress);
    chat.on_task_started();
    chat.on_agent_message_delta("partial output".to_string());

    chat.on_interrupted_turn(TurnAbortReason::Interrupted);

    let inserted = drain_insert_history(&mut rx);
    assert!(
        inserted.iter().all(|cell| {
            let rendered = lines_to_single_string(cell);
            !rendered.contains("Conversation interrupted")
                && !rendered.contains("Model interrupted to submit steer instructions.")
        }),
        "unexpected interrupted-turn notice in side conversation: {inserted:?}"
    );
}

fn assert_side_rename_rejected(
    rx: &mut tokio::sync::mpsc::UnboundedReceiver<AppEvent>,
    op_rx: &mut tokio::sync::mpsc::UnboundedReceiver<Op>,
) {
    let event = rx
        .try_recv()
        .expect("expected side conversation rename error");
    match event {
        AppEvent::InsertHistoryCell(cell) => {
            let rendered = lines_to_single_string(&cell.display_lines(/*width*/ 80));
            assert!(
                rendered.contains("Side conversations are ephemeral and cannot be renamed."),
                "expected side conversation rename error, got {rendered:?}"
            );
        }
        other => panic!("expected InsertHistoryCell error, got {other:?}"),
    }
    assert!(rx.try_recv().is_err(), "expected no follow-up events");
    assert!(op_rx.try_recv().is_err(), "expected no rename op");
}

#[tokio::test]
async fn slash_rename_is_rejected_for_side_threads() {
    let (mut chat, mut rx, mut op_rx) = make_chatwidget_manual(/*model_override*/ None).await;
    chat.set_thread_rename_block_message(
        "Side conversations are ephemeral and cannot be renamed.".to_string(),
    );

    for command in [SlashCommand::Rename, SlashCommand::AutoRename] {
        chat.dispatch_command(command);
        assert_side_rename_rejected(&mut rx, &mut op_rx);
    }
}

#[tokio::test]
async fn slash_rename_with_args_is_rejected_for_side_threads() {
    let (mut chat, mut rx, mut op_rx) = make_chatwidget_manual(/*model_override*/ None).await;
    chat.set_thread_rename_block_message(
        "Side conversations are ephemeral and cannot be renamed.".to_string(),
    );

    chat.dispatch_command_with_args(SlashCommand::Rename, "investigate".to_string(), Vec::new());
    assert_side_rename_rejected(&mut rx, &mut op_rx);
}

#[tokio::test]
async fn slash_commands_without_side_flag_are_rejected_for_side_threads() {
    let (mut chat, mut rx, mut op_rx) = make_chatwidget_manual(/*model_override*/ None).await;
    chat.set_side_conversation_active(/*active*/ true);

    chat.dispatch_command(SlashCommand::Review);

    let event = rx
        .try_recv()
        .expect("expected side conversation slash command error");
    match event {
        AppEvent::InsertHistoryCell(cell) => {
            let rendered = lines_to_single_string(&cell.display_lines(/*width*/ 80));
            assert!(
                rendered.contains(
                    "'/review' is unavailable in side conversations. Press Ctrl+C to return to the main thread first."
                ),
                "expected side conversation slash command error, got {rendered:?}"
            );
        }
        other => panic!("expected InsertHistoryCell error, got {other:?}"),
    }
    assert!(rx.try_recv().is_err(), "expected no follow-up events");
    assert!(op_rx.try_recv().is_err(), "expected no review op");

    chat.bottom_pane
        .set_composer_text("/review".into(), Vec::new(), Vec::new());
    let images = vec!["https://example.com/image.png".to_string()];
    chat.bottom_pane.set_remote_image_urls(images.clone());
    chat.handle_key_event(KeyEvent::from(KeyCode::Esc));
    chat.handle_key_event(KeyEvent::from(KeyCode::Enter));
    assert_eq!(chat.bottom_pane.composer_text(), "/review");
    assert_eq!(chat.bottom_pane.remote_image_urls(), images);
}

#[tokio::test]
async fn slash_side_is_rejected_for_side_threads() {
    let (mut chat, mut rx, mut op_rx) = make_chatwidget_manual(/*model_override*/ None).await;
    chat.set_side_conversation_active(/*active*/ true);

    chat.dispatch_command(SlashCommand::Side);

    let event = rx
        .try_recv()
        .expect("expected side conversation slash command error");
    match event {
        AppEvent::InsertHistoryCell(cell) => {
            let rendered = lines_to_single_string(&cell.display_lines(/*width*/ 80));
            assert!(
                rendered.contains(
                    "'/side' is unavailable in side conversations. Press Ctrl+C to return to the main thread first."
                ),
                "expected side conversation slash command error, got {rendered:?}"
            );
        }
        other => panic!("expected InsertHistoryCell error, got {other:?}"),
    }
    assert!(rx.try_recv().is_err(), "expected no follow-up events");
    assert!(
        op_rx.try_recv().is_err(),
        "expected no side conversation op"
    );
}

#[tokio::test]
async fn side_aliases_are_rejected_during_review_mode() {
    for (command, name) in [(SlashCommand::Side, "side"), (SlashCommand::Btw, "btw")] {
        let (mut chat, mut rx, mut op_rx) = make_chatwidget_manual(/*model_override*/ None).await;
        chat.review.is_review_mode = true;

        chat.dispatch_command(command);

        let event = rx
            .try_recv()
            .expect("expected review-mode side conversation error");
        match event {
            AppEvent::InsertHistoryCell(cell) => {
                let rendered = lines_to_single_string(&cell.display_lines(/*width*/ 80));
                assert!(
                    rendered.contains(&format!(
                        "'/{name}' is unavailable while code review is running."
                    )),
                    "expected review-mode side conversation error, got {rendered:?}"
                );
            }
            other => panic!("expected InsertHistoryCell error, got {other:?}"),
        }
        assert!(rx.try_recv().is_err(), "expected no follow-up events");
        assert!(
            op_rx.try_recv().is_err(),
            "expected no side conversation op"
        );
    }
}

#[tokio::test]
async fn slash_btw_is_rejected_before_the_session_starts() {
    let (mut chat, mut rx, mut op_rx) = make_chatwidget_manual(/*model_override*/ None).await;

    chat.dispatch_command(SlashCommand::Btw);

    let event = rx
        .try_recv()
        .expect("expected pre-session btw conversation error");
    match event {
        AppEvent::InsertHistoryCell(cell) => {
            let rendered = lines_to_single_string(&cell.display_lines(/*width*/ 80));
            assert!(
                rendered.contains("'/btw' is unavailable before the session starts."),
                "expected pre-session btw conversation error, got {rendered:?}"
            );
        }
        other => panic!("expected InsertHistoryCell error, got {other:?}"),
    }
    assert!(rx.try_recv().is_err(), "expected no follow-up events");
    assert!(
        op_rx.try_recv().is_err(),
        "expected no side conversation op"
    );
}

#[tokio::test]
async fn submit_user_message_as_plain_user_turn_does_not_run_shell_commands() {
    let (mut chat, _rx, mut op_rx) = make_chatwidget_manual(/*model_override*/ None).await;
    chat.thread_id = Some(ThreadId::new());

    chat.submit_user_message_as_plain_user_turn("!echo hello".into());

    let expected = vec![UserInput::Text {
        text: "!echo hello".to_string(),
        text_elements: Vec::new(),
    }];
    assert_matches!(op_rx.try_recv(), Ok(Op::UserTurn { items, .. }) if items == expected);
    let client_id = chat
        .input_queue
        .pending_user_message_client_id
        .clone()
        .expect("pending side question");
    chat.restore_rejected_user_message(&client_id, "Daybreak required".into());
    let draft = chat.bottom_pane.composer_draft_snapshot();
    assert_eq!(draft.text, "!echo hello");
    assert_eq!(draft.shell_mode, Some(false));

    chat.handle_key_event(KeyCode::Enter.into());
    assert_matches!(op_rx.try_recv(), Ok(Op::UserTurn { items, .. }) if items == expected);
}

#[tokio::test]
async fn side_aliases_without_args_start_empty_side_conversations() {
    for input in ["/side", "/btw"] {
        let (mut chat, mut rx, mut op_rx) = make_chatwidget_manual(/*model_override*/ None).await;
        let parent_thread_id = ThreadId::new();
        chat.thread_id = Some(parent_thread_id);
        chat.on_task_started();
        chat.bottom_pane
            .set_composer_text(input.to_string(), Vec::new(), Vec::new());

        chat.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));

        assert_matches!(rx.try_recv(), Ok(AppEvent::FollowTranscript));
        assert_matches!(
            rx.try_recv(),
            Ok(AppEvent::StartSide {
                parent_thread_id: emitted_parent_thread_id,
                user_message: None,
                mode: crate::app_event::SideStartMode::Reuse,
            }) if emitted_parent_thread_id == parent_thread_id
        );
        assert!(
            op_rx.try_recv().is_err(),
            "bare {input} should not submit an op on the parent thread"
        );
        assert!(chat.input_queue.queued_user_messages.is_empty());
    }
}

#[tokio::test]
async fn side_aliases_request_forked_questions_while_task_running() {
    for input in ["/side explore the codebase", "/btw explore the codebase"] {
        let (mut chat, mut rx, mut op_rx) = make_chatwidget_manual(/*model_override*/ None).await;
        let parent_thread_id = ThreadId::new();
        chat.thread_id = Some(parent_thread_id);
        chat.local_settings.tui.status_line = Some(vec!["model-with-reasoning".to_string()]);
        chat.refresh_status_line();
        chat.on_task_started();
        chat.show_welcome_banner = false;
        chat.bottom_pane
            .set_composer_text(input.to_string(), Vec::new(), Vec::new());

        chat.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));

        assert_matches!(rx.try_recv(), Ok(AppEvent::FollowTranscript));
        assert_matches!(
            rx.try_recv(),
            Ok(AppEvent::StartSide {
                parent_thread_id: emitted_parent_thread_id,
                user_message: Some(user_message),
                mode: crate::app_event::SideStartMode::New,
            }) if emitted_parent_thread_id == parent_thread_id
                && user_message
                    == UserMessage {
                        text: "explore the codebase".to_string(),
                        local_images: Vec::new(),
                        remote_image_urls: Vec::new(),
                        text_elements: Vec::new(),
                        mention_bindings: Vec::new(),
                    }
        );
        assert!(
            op_rx.try_recv().is_err(),
            "expected no op on the parent thread"
        );

        if input.starts_with("/side") {
            let width = 80;
            let height = chat.desired_height(width);
            let mut terminal =
                Terminal::new(TestBackend::new(width, height)).expect("create terminal");
            terminal
                .draw(|f| chat.render(f.area(), f.buffer_mut()))
                .expect("draw side conversation footer");
            assert_chatwidget_snapshot!(
                "slash_side_requests_forked_side_question_while_task_running",
                normalized_backend_snapshot(terminal.backend())
            );
        }
    }
}

#[tokio::test]
async fn side_context_label_preserves_status_line_snapshot() {
    let (mut chat, _rx, _op_rx) = make_chatwidget_manual(/*model_override*/ None).await;
    chat.show_welcome_banner = false;
    chat.local_settings.tui.status_line = Some(vec!["model-name".to_string()]);
    chat.refresh_status_line();
    chat.set_side_conversation_active(/*active*/ true);
    chat.set_composer_mode(crate::bottom_pane::ComposerMode::Side);
    chat.set_side_conversation_context_label(Some(
        "Side from main thread · ctrl+/ to switch · ctrl+c to close".to_string(),
    ));

    let width = 80;
    let height = chat.desired_height(width);
    let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("create terminal");
    terminal
        .draw(|f| chat.render(f.area(), f.buffer_mut()))
        .expect("draw side conversation footer");
    assert_chatwidget_snapshot!(
        "side_context_label_preserves_status_line",
        terminal.backend()
    );
}

#[tokio::test]
async fn side_context_label_shows_parent_status_snapshot() {
    let (mut chat, _rx, _op_rx) = make_chatwidget_manual(/*model_override*/ None).await;
    chat.show_welcome_banner = false;
    chat.set_side_conversation_active(/*active*/ true);
    chat.set_composer_mode(crate::bottom_pane::ComposerMode::Side);
    chat.set_side_conversation_context_label(Some(
        "Side from main thread · main needs input · ctrl+/ to switch · ctrl+c to close".to_string(),
    ));

    let width = 80;
    let height = chat.desired_height(width);
    let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("create terminal");
    terminal
        .draw(|f| chat.render(f.area(), f.buffer_mut()))
        .expect("draw side conversation footer");
    assert_chatwidget_snapshot!(
        "side_context_label_shows_parent_status",
        normalized_backend_snapshot(terminal.backend())
    );
}

#[tokio::test]
async fn side_context_label_shows_hidden_side_snapshot() {
    let (mut chat, _rx, _op_rx) = make_chatwidget_manual(/*model_override*/ None).await;
    chat.show_welcome_banner = false;
    chat.local_settings.tui.status_line = Some(vec!["model-name".to_string()]);
    chat.refresh_status_line();
    let label = "ctrl+/ for side";
    chat.set_side_conversation_context_label(Some(label.to_string()));

    let width = 80;
    let height = chat.desired_height(width);
    let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("create terminal");
    terminal
        .draw(|f| chat.render(f.area(), f.buffer_mut()))
        .expect("draw hidden side conversation footer");
    let hint = terminal
        .backend()
        .buffer()
        .content()
        .windows(label.len())
        .find(|cells| {
            cells
                .iter()
                .map(ratatui::buffer::Cell::symbol)
                .collect::<String>()
                == label
        })
        .expect("side shortcut");
    let key_style = crate::key_hint::ctrl(KeyCode::Char('/')).spans()[0].style;
    let secondary_style = crate::style::secondary_text_style();
    let styles = [0, 4, 5, 7].map(|i| (hint[i].fg, hint[i].modifier));
    assert_eq!(
        styles,
        [key_style, key_style, key_style, secondary_style].map(|style| (
            style.fg.unwrap_or(ratatui::style::Color::Reset),
            style.add_modifier,
        )),
    );
    assert_chatwidget_snapshot!("side_context_label_shows_hidden_side", terminal.backend());
}

#[tokio::test]
async fn temporary_side_rejects_navigation_and_mutating_commands() {
    for command in [
        SlashCommand::Btw,
        SlashCommand::Rename,
        SlashCommand::New,
        SlashCommand::Clear,
        SlashCommand::Resume,
        SlashCommand::Worktree,
        SlashCommand::Compact,
        SlashCommand::Delete,
    ] {
        let (mut chat, mut rx, mut op_rx) = make_chatwidget_manual(/*model_override*/ None).await;
        chat.thread_id = Some(ThreadId::new());
        chat.set_side_conversation_active(/*active*/ true);
        chat.set_thread_rename_block_message(
            "Side conversations are ephemeral and cannot be renamed.",
        );

        chat.dispatch_command(command);

        let Ok(AppEvent::InsertHistoryCell(cell)) = rx.try_recv() else {
            panic!("expected temporary-side command error for {command:?}");
        };
        let rendered = lines_to_single_string(&cell.display_lines(/*width*/ 200));
        let name = command.command();
        assert_eq!(
            rendered,
            if command == SlashCommand::Rename {
                "■ Side conversations are ephemeral and cannot be renamed.\n".to_string()
            } else {
                format!(
                    "■ '/{name}' is unavailable in side conversations. Press Ctrl+C to return to the main thread first.\n"
                )
            }
        );
        assert!(rx.try_recv().is_err(), "{command:?}");
        assert!(op_rx.try_recv().is_err(), "{command:?}");
        assert!(!chat.bottom_pane.has_active_view(), "{command:?}");
    }

    let (mut chat, mut rx, mut op_rx) = make_chatwidget_manual(/*model_override*/ None).await;
    chat.thread_id = Some(ThreadId::new());
    for command in [SlashCommand::SendLast, SlashCommand::Sync] {
        chat.dispatch_command(command);
        let errors = drain_insert_history(&mut rx);
        assert!(lines_to_single_string(&errors[0]).contains("only available in Side"));
    }
    chat.set_side_conversation_active(/*active*/ true);
    assert_eq!(chat.last_side_reply_markdown(), None);
    chat.transcript.last_agent_markdown = Some("displayed reply".to_string());
    chat.transcript.last_agent_source = Some("original reply".to_string());
    assert_eq!(chat.last_side_reply_markdown(), Some("original reply"));

    chat.dispatch_command(SlashCommand::Fork);
    assert_matches!(
        rx.try_recv(),
        Ok(AppEvent::SideConversationAction {
            action: crate::app_event::SideConversationAction::Fork { name: None },
        })
    );
    chat.dispatch_command_with_args(SlashCommand::Fork, "saved chat".to_string(), Vec::new());
    assert_matches!(rx.try_recv(), Ok(AppEvent::SideConversationAction {
        action: crate::app_event::SideConversationAction::Fork { name: Some(name) },
    }) if name == "saved chat");
    chat.dispatch_command(SlashCommand::Sync);
    assert_matches!(
        rx.try_recv(),
        Ok(AppEvent::SideConversationAction {
            action: crate::app_event::SideConversationAction::Sync,
        })
    );
    chat.dispatch_command_with_args(SlashCommand::Sync, "unexpected".to_string(), Vec::new());
    let errors = drain_insert_history(&mut rx);
    assert!(lines_to_single_string(&errors[0]).contains("Usage: /sync"));
    assert!(rx.try_recv().is_err());

    chat.on_task_started();
    for command in [SlashCommand::Fork, SlashCommand::Sync] {
        chat.dispatch_command(command);
        let errors = drain_insert_history(&mut rx);
        assert!(
            lines_to_single_string(&errors[0]).contains("disabled while a task is in progress")
        );
        assert!(rx.try_recv().is_err());
    }
    chat.dispatch_command_with_args(
        SlashCommand::SendLast,
        "use this result".to_string(),
        Vec::new(),
    );
    assert_matches!(rx.try_recv(), Ok(AppEvent::SideConversationAction {
        action: crate::app_event::SideConversationAction::SendLast { text },
    }) if text == "use this result");
    assert!(op_rx.try_recv().is_err());
    assert!(!chat.bottom_pane.has_active_view());
}

#[tokio::test]
async fn temporary_side_rejects_inline_rename() {
    let (mut chat, mut rx, mut op_rx) = make_chatwidget_manual(/*model_override*/ None).await;
    chat.set_side_conversation_active(/*active*/ true);
    chat.set_thread_rename_block_message("Side conversations are ephemeral and cannot be renamed.");
    chat.dispatch_command_with_args(SlashCommand::Rename, "investigate".to_string(), Vec::new());
    let errors = drain_insert_history(&mut rx);
    assert!(
        lines_to_single_string(&errors[0])
            .contains("Side conversations are ephemeral and cannot be renamed.")
    );
    assert!(!chat.bottom_pane.has_active_view());
    assert!(op_rx.try_recv().is_err());
}
