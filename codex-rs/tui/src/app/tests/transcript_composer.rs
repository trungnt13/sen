//! Regression coverage for transcript viewer input, prompt selection, and restoration.
//!
//! The default-off feature must leave the existing viewer and its draft intact.
//! Analytics also preserves the composer and stays separate from transcript backtracking.

use super::*;
use crate::pager_overlay::TranscriptHistoryState;
use crate::test_support::test_path_display;
use crossterm::event::KeyCode;
use crossterm::event::KeyEvent;
use crossterm::event::KeyModifiers;
use pretty_assertions::assert_eq;

pub(super) fn buffer_text(buffer: &ratatui::buffer::Buffer) -> String {
    buffer
        .content()
        .chunks(usize::from(buffer.area.width))
        .map(|row| {
            row.iter()
                .map(ratatui::buffer::Cell::symbol)
                .collect::<String>()
                .trim_end()
                .to_string()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

async fn press_key(
    app: &mut App,
    tui: &mut crate::tui::Tui,
    app_server: &mut AppServerSession,
    code: KeyCode,
) -> Result<()> {
    app.handle_tui_event(
        tui,
        app_server,
        TuiEvent::Key(KeyEvent::new(code, KeyModifiers::NONE)),
    )
    .await?;
    Ok(())
}

#[tokio::test]
async fn proposed_plan_preserves_interleaved_warnings_in_transcript_and_reflow() -> Result<()> {
    let (mut app, _rx, _op_rx) = make_test_app_with_channels().await;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    let fragment = |text: &'static str, continuation| -> Arc<dyn HistoryCell> {
        Arc::new(history_cell::new_proposed_plan_stream(
            vec![Line::from(text)],
            continuation,
        ))
    };
    let plan = |emitted_cells| {
        AppEvent::ConsolidateProposedPlan(crate::streaming::controller::FinalizedPlan {
            source: "First\n\nSecond".into(),
            emitted_cells,
        })
    };
    let warning: Arc<dyn HistoryCell> =
        Arc::new(history_cell::new_warning_event("Diagnostic".into()));
    app.transcript_cells = vec![
        fragment("First", /*continuation*/ false),
        warning.clone(),
        fragment("Second", /*continuation*/ true),
    ];
    app.open_transcript_overlay(&mut tui);
    app.apply_stream_event(&mut tui, plan(/*emitted_cells*/ 2))?;

    assert_eq!(app.transcript_cells.len(), 2);
    assert!(Arc::ptr_eq(&app.transcript_cells[1], &warning));
    let Some(Overlay::Transcript(overlay)) = &mut app.overlay else {
        panic!("viewer closed")
    };
    let area = ratatui::layout::Rect::new(0, 0, 60, 16);
    let mut buffer = ratatui::buffer::Buffer::empty(area);
    overlay.render(area, &mut buffer);
    let viewer = buffer_text(&buffer);
    let first = viewer.find("First").expect("first plan step");
    let second = viewer.find("Second").expect("second plan step");
    let notice = viewer.find("Diagnostic").expect("interleaved warning");
    assert!(first < second && second < notice);
    assert!(app.transcript_reflow.has_pending_reflow());
    let lines = app
        .render_transcript_lines_for_reflow(/*width*/ 60)
        .lines
        .iter()
        .map(rendered_line_text)
        .filter(|line| !line.trim().is_empty())
        .collect::<Vec<_>>();
    insta::assert_snapshot!(lines.join("\n"), @r"
    • Proposed Plan
      First
      Second
    ");
    // No fragments were emitted for this completion. Leave the interrupted plan intact.
    let previous = fragment("Interrupted", /*continuation*/ false);
    let (mut app, _rx, _op_rx) = make_test_app_with_channels().await;
    app.transcript_cells = vec![previous.clone()];
    app.apply_stream_event(&mut tui, plan(/*emitted_cells*/ 0))?;
    assert_eq!(app.transcript_cells.len(), 2);
    assert!(Arc::ptr_eq(&app.transcript_cells[0], &previous));
    Ok(())
}

#[tokio::test]
async fn interleaved_notices_preserve_the_answer_in_transcript_and_reflow() -> Result<()> {
    let mut screens = Vec::new();
    for trailing_error in [false, true] {
        let (mut app, _rx, _op_rx) = make_test_app_with_channels().await;
        let mut tui = crate::tui::test_support::make_test_tui()?;
        app.transcript_cells = vec![
            Arc::new(AgentMarkdownCell::new(
                "Earlier answer".into(),
                &app.config.cwd,
            )),
            Arc::new(AgentMessageCell::new(
                vec!["Introduction".into()],
                /*is_first_line*/ true,
            )),
            // Visible in Ctrl+T but hidden in native scrollback.
            Arc::new(history_cell::new_warning_event("Diagnostic".into())),
        ];
        let error = Arc::new(history_cell::new_error_event(
            "Failed to paste image: no image on clipboard".into(),
        ));
        let tail = Arc::new(AgentMessageCell::new(
            vec!["Conclusion".into()],
            /*is_first_line*/ false,
        ));
        let last: [Arc<dyn HistoryCell>; 2] = if trailing_error {
            [tail, error]
        } else {
            [error, tail]
        };
        app.transcript_cells.extend(last);
        app.open_transcript_overlay(&mut tui);
        app.handle_consolidate_agent_message(
            &mut tui,
            AgentMarkdownCell::new("Introduction\n\nConclusion".into(), &app.config.cwd),
            /*emitted_cells*/ 2,
            ConsolidationScrollbackReflow::IfResizeReflowRan,
            /*deferred_history_cell*/ None,
        )?;

        // Only a visible notice between fragments warrants clearing native scrollback.
        assert_eq!(app.transcript_reflow.has_pending_reflow(), !trailing_error);
        for width in [80, 60, 80] {
            let rendered = app.render_transcript_lines_for_reflow(width);
            let lines = rendered
                .lines
                .iter()
                .map(rendered_line_text)
                .filter(|line| !line.trim().is_empty())
                .collect::<Vec<_>>();
            assert_eq!(
                lines,
                [
                    "• Earlier answer",
                    "• Introduction",
                    "  Conclusion",
                    "■ Failed to paste image: no image on clipboard",
                ]
            );
        }
        let area = Rect::new(
            /*x*/ 0, /*y*/ 0, /*width*/ 80, /*height*/ 16,
        );
        let mut buffer = ratatui::buffer::Buffer::empty(area);
        let Some(Overlay::Transcript(overlay)) = &mut app.overlay else {
            panic!("viewer closed")
        };
        overlay.render(area, &mut buffer);
        screens.push(buffer_text(&buffer));
    }
    assert_eq!(screens[0], screens[1]);
    insta::assert_snapshot!(screens[0]);
    Ok(())
}

#[tokio::test]
async fn transcript_flag_off_preserves_viewer_and_backtracking() -> Result<()> {
    let (mut app, mut app_event_rx, _op_rx) = make_test_app_with_channels().await;
    let keymap_config = toml::from_str("[composer]\nsubmit = [\"ctrl-x enter\"]")?;
    app.keymap =
        crate::keymap::RuntimeKeymap::from_config(&keymap_config).expect("valid composer chord");
    app.update_chat_keymap(keymap_config);
    let mut app_server = start_config_write_test_app_server(&app).await?;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    let session = test_thread_session(ThreadId::new(), app.config.cwd.to_path_buf());
    app.configure_test_session(session);
    app.transcript_cells = ["first", "second"]
        .map(|message| {
            Arc::new(UserHistoryCell {
                message: message.into(),
                text_elements: Vec::new(),
                local_image_paths: Vec::new(),
                remote_image_urls: Vec::new(),
                presentation: Default::default(),
            }) as Arc<dyn HistoryCell>
        })
        .to_vec();
    app.chat_widget
        .apply_external_edit("preserved draft".into());
    app.open_transcript_overlay(&mut tui);
    for event in [
        TuiEvent::Paste("not composer input".into()),
        TuiEvent::Key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE)),
    ] {
        app.handle_tui_event(&mut tui, &mut app_server, event)
            .await?;
    }
    assert_eq!(
        app.chat_widget.composer_text_with_pending(),
        "preserved draft"
    );
    let chord_prefix = KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL);
    app.handle_tui_event(&mut tui, &mut app_server, TuiEvent::Key(chord_prefix))
        .await?;
    assert!(!app.key_chord_matcher.is_pending());
    assert!(!app.backtrack.overlay_preview_active);
    let area = Rect::new(
        /*x*/ 0, /*y*/ 0, /*width*/ 100, /*height*/ 12,
    );
    let mut buffer = ratatui::buffer::Buffer::empty(area);
    let Some(Overlay::Transcript(overlay)) = &mut app.overlay else {
        panic!("viewer closed")
    };
    overlay.render(area, &mut buffer);
    insta::assert_snapshot!("transcript_flag_off_viewer", buffer_text(&buffer));
    for (key, selected) in [
        (KeyCode::Esc, 1),
        (KeyCode::Left, 0),
        (KeyCode::Right, 1),
        (KeyCode::Right, 1),
    ] {
        if let Some(Overlay::Transcript(overlay)) = app.overlay.as_mut() {
            overlay.set_history_state(TranscriptHistoryState::LoadingBeginning);
            overlay.render(area, &mut buffer);
            assert_eq!(
                overlay.set_history_state(TranscriptHistoryState::LoadingBeginning),
                TranscriptHistoryState::LoadingBeginning,
            );
        }
        press_key(&mut app, &mut tui, &mut app_server, key).await?;
        let Some(Overlay::Transcript(overlay)) = app.overlay.as_mut() else {
            panic!("viewer closed")
        };
        assert_eq!(
            overlay.set_history_state(TranscriptHistoryState::Complete),
            TranscriptHistoryState::LoadingOlder,
        );
        assert_eq!(app.backtrack.nth_user_message, selected);
    }
    press_key(&mut app, &mut tui, &mut app_server, KeyCode::Enter).await?;
    assert!(app.overlay.is_none());
    assert!(
        std::iter::from_fn(|| app_event_rx.try_recv().ok()).any(|event| matches!(
            event,
            AppEvent::RevertSessionForPromptEdit {
                selected_cell,
                ..
            } if Arc::ptr_eq(&selected_cell, &app.transcript_cells[crate::app_backtrack::nth_user_position(&app.transcript_cells, /*nth*/ 1).unwrap()])
        ))
    );
    Ok(())
}

async fn assert_transcript_close_repaints_inline_draft(mut app: Box<App>) -> Result<()> {
    let mut app_server = start_config_write_test_app_server(&app).await?;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    app.chat_widget.insert_str("EDGE-DRAFT-MUST-SURVIVE");
    app.handle_tui_event(&mut tui, &mut app_server, TuiEvent::Draw)
        .await?;
    let inline_viewport = tui.terminal.viewport_area;
    app.open_transcript_overlay(&mut tui);
    tui.enter_alt_screen()?;
    app.insert_history_cell(
        &mut tui,
        Box::new(PlainHistoryCell::new(vec!["arrived in transcript".into()])),
    );
    let deferred_history = app.deferred_history_lines.clone();
    assert!(!deferred_history.is_empty());
    app.apply_raw_output_mode(&mut tui, /*enabled*/ true, /*notify*/ false);
    app.handle_tui_event(&mut tui, &mut app_server, TuiEvent::Draw)
        .await?;
    assert_eq!(app.deferred_history_lines, deferred_history);
    assert!(app.transcript_reflow.has_pending_reflow());

    app.handle_tui_event(
        &mut tui,
        &mut app_server,
        TuiEvent::Key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL)),
    )
    .await?;
    assert_eq!(tui.terminal.viewport_area, inline_viewport);
    app.handle_tui_event(&mut tui, &mut app_server, TuiEvent::Draw)
        .await?;
    assert!(!app.transcript_reflow.has_pending_reflow());
    assert!(app.deferred_history_lines.is_empty());

    insta::assert_snapshot!(
        "transcript_close_restores_inline_draft",
        buffer_text(crate::custom_terminal::test_support::last_rendered_buffer(
            &tui.terminal
        ))
        .replace(&test_path_display("/tmp/project"), "/tmp/project")
    );
    Ok(())
}

#[tokio::test]
async fn transcript_viewer_close_repaints_preserved_inline_draft() -> Result<()> {
    assert_transcript_close_repaints_inline_draft(make_test_app().await).await
}
