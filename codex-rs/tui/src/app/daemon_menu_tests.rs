use super::*;
use crate::app::test_support::make_test_app;
use crate::chatwidget::tests::helpers::render_bottom_popup;
use crate::chatwidget::tests::make_chatwidget_manual_with_sender;
use crate::status::remote_connection::RemoteConnectionStatus;
use crossterm::event::KeyCode;
use pretty_assertions::assert_eq;

#[tokio::test]
async fn daemon_version_notice_preserves_manual_update_guidance() {
    let mut app = make_test_app().await;
    app.app_server_target = AppServerTarget::LocalDaemon {
        allow_embedded_fallback: true,
        endpoint: crate::RemoteAppServerEndpoint::UnixSocket {
            socket_path: AbsolutePathBuf::relative_to_current_dir("codex.sock").unwrap(),
        },
    };
    let view = app.agents_overview_view(Vec::new(), /*selected_thread_id*/ None);
    app.chat_widget.show_bottom_pane_view(Box::new(view));
    let mut notices = Vec::new();
    for (client, server, comparison) in [
        ("0.155.0-alpha.23", "0.155.0-alpha.22", "older than"),
        ("0.155.0-alpha.23", "0.156.0", "different from"),
        ("0.0.0", "0.156.0", "different from"),
    ] {
        app.local_settings.tui.show_server_version_notice = true;
        assert_eq!(
            app.initialize_server_version_notice(client, Some(server)),
            Some(format!(
                "A background Codex service is running v{server}, {comparison} your SEN CLI v{client}."
            ))
        );
        let overview = render_bottom_popup(&app.chat_widget, /*width*/ 100);
        notices.push(
            overview
                .lines()
                .find(|line| line.contains("Service v"))
                .unwrap()
                .trim()
                .to_string(),
        );
        assert_eq!(app.pending_update_action, None);

        app.local_settings.tui.show_server_version_notice = false;
        assert_eq!(
            app.initialize_server_version_notice(client, Some(server)),
            None
        );
        assert_eq!(
            app.agents_overview
                .view_state
                .lock()
                .unwrap()
                .server_version_notice,
            None
        );
    }
    insta::assert_snapshot!(notices.join("\n"), @"
    Service v0.155.0-alpha.22 < SEN CLI v0.155.0-alpha.23 · /daemon
    Service v0.156.0 ≠ SEN CLI v0.155.0-alpha.23 · /daemon
    Service v0.156.0 ≠ SEN CLI v0.0.0 · /daemon
    ");
}

#[tokio::test]
async fn daemon_menu_keeps_status_but_offers_no_builtin_update() {
    let mut app = make_test_app().await;
    let (chat, _, mut rx, _) = make_chatwidget_manual_with_sender().await;
    app.chat_widget = chat;
    app.daemon_cli_executable =
        Some(AbsolutePathBuf::from_absolute_path(std::env::current_exe().unwrap()).unwrap());
    app.app_server_target = AppServerTarget::LocalDaemon {
        allow_embedded_fallback: true,
        endpoint: crate::RemoteAppServerEndpoint::UnixSocket {
            socket_path: AbsolutePathBuf::relative_to_current_dir("codex.sock").unwrap(),
        },
    };
    app.chat_widget.remote_connection = Some(RemoteConnectionStatus {
        address: "local".into(),
        version: Some("v0.153.0".into()),
        is_local_daemon: true,
        is_managed_daemon: true,
    });
    app.initialize_server_version_notice("0.154.0", Some("0.153.0"));
    let view = app.agents_overview_view(Vec::new(), /*selected_thread_id*/ None);
    app.chat_widget.show_bottom_pane_view(Box::new(view));
    let overview = render_bottom_popup(&app.chat_widget, /*width*/ 80);
    insta::assert_snapshot!(overview.lines().find(|line| line.contains("Service v")).unwrap().trim(), @"Service v0.153.0 < SEN CLI v0.154.0 · /daemon");
    app.open_daemon_menu(/*policy_error*/ None);
    insta::assert_snapshot!(
        "sen_disabled_daemon_updates",
        render_bottom_popup(&app.chat_widget, /*width*/ 80)
    );
    app.chat_widget.handle_key_event(KeyCode::Esc.into());
    for source in [
        DaemonUpdateSource::PublicStable,
        DaemonUpdateSource::ThisCli,
    ] {
        app.confirm_daemon_update(source);
        assert!(rx.try_recv().is_err());
        assert_eq!(app.pending_update_action, None);
        // The blocked update opens a menu; close it before the next direct call.
        app.chat_widget.handle_key_event(KeyCode::Esc.into());
        assert!(rx.try_recv().is_err());
    }

    app.open_daemon_menu(/*policy_error*/ None);
    let mut terminal = crate::custom_terminal::Terminal::with_options(
        crate::test_backend::VT100Backend::new(/*width*/ 120, /*height*/ 30),
    )
    .unwrap();
    let area = Rect::new(0, 0, 120, 30);
    terminal.set_viewport_area(area);
    crate::terminal_palette::with_test_default_colors(
        crate::terminal_probe::DefaultColors {
            fg: (229, 229, 229),
            bg: (30, 40, 56),
        },
        || {
            terminal
                .draw(|frame| app.chat_widget.render(area, frame.buffer_mut()))
                .unwrap()
        },
    );
    app.chat_widget.handle_key_event(KeyCode::Enter.into());
    assert!(matches!(
        rx.try_recv().unwrap(),
        AppEvent::ConfirmDaemonRestart
    ));
    app.confirm_daemon_restart();
    insta::assert_snapshot!(
        "daemon_restart_confirmation",
        render_bottom_popup(&app.chat_widget, /*width*/ 80)
    );
    crate::terminal_palette::with_test_default_colors(
        crate::terminal_probe::DefaultColors {
            fg: (229, 229, 229),
            bg: (30, 40, 56),
        },
        || {
            // Simulate a terminal that erased the menu's blank tails with its default
            // background rather than the cached panel color.
            use std::io::Write;
            for y in 0..area.height {
                write!(terminal.backend_mut(), "\x1b[{};25H\x1b[0m\x1b[K", y + 1).unwrap();
            }
            terminal
                .draw(|frame| app.chat_widget.render(area, frame.buffer_mut()))
                .unwrap();
            let expected = crate::custom_terminal::test_support::last_rendered_buffer(&terminal);
            let screen = terminal.backend().vt100().screen();
            for y in 0..area.height {
                for x in 24..96 {
                    let expected_bg = match expected[(x, y)].bg {
                        ratatui::style::Color::Rgb(r, g, b) => vt100::Color::Rgb(r, g, b),
                        ratatui::style::Color::Reset => vt100::Color::Default,
                        _ => continue,
                    };
                    assert_eq!(
                        screen.cell(y, x).unwrap().bgcolor(),
                        expected_bg,
                        "at {x}, {y}: {:?}",
                        expected[(x, y)]
                    );
                }
            }
        },
    );
    // Cancel is the default; a confirmed restart stays in the TUI.
    app.chat_widget.handle_key_event(KeyCode::Enter.into());
    assert!(rx.try_recv().is_err());
    app.confirm_daemon_restart();
    app.chat_widget.handle_key_event(KeyCode::Down.into());
    app.chat_widget.handle_key_event(KeyCode::Enter.into());
    assert!(matches!(rx.try_recv().unwrap(), AppEvent::RunDaemonRestart));

    // A local socket alone does not mean Codex can restart its owner.
    app.chat_widget
        .remote_connection
        .as_mut()
        .unwrap()
        .is_managed_daemon = false;
    app.open_daemon_menu(/*policy_error*/ None);
    insta::assert_snapshot!(
        "daemon_unmanaged",
        render_bottom_popup(&app.chat_widget, /*width*/ 80)
    );
    app.chat_widget.handle_key_event(KeyCode::Enter.into());
    assert!(rx.try_recv().is_err());
    app.confirm_daemon_restart();
    assert!(rx.try_recv().is_err());
    app.chat_widget.handle_key_event(KeyCode::Esc.into());
    assert!(rx.try_recv().is_err());

    // Embedded mode and a missing CLI cannot offer updates or restart a daemon.
    app.app_server_target = AppServerTarget::Embedded;
    app.chat_widget.remote_connection = None;
    for executable in [app.daemon_cli_executable.clone(), None] {
        app.daemon_cli_executable = executable;
        app.open_daemon_menu(/*policy_error*/ None);
        for key in [KeyCode::Enter, KeyCode::Down, KeyCode::Enter] {
            app.chat_widget.handle_key_event(key.into());
        }
        assert!(rx.try_recv().is_err());
        assert_eq!(app.pending_update_action, None);
        app.confirm_daemon_restart();
        assert!(rx.try_recv().is_err());
        app.chat_widget.handle_key_event(KeyCode::Esc.into());
        assert!(rx.try_recv().is_err());
    }
}

#[tokio::test]
async fn unavailable_daemon_menu_offers_guidance_without_update_actions() {
    let mut app = make_test_app().await;
    app.daemon_cli_executable =
        Some(AbsolutePathBuf::from_absolute_path(std::env::current_exe().unwrap()).unwrap());
    let (chat, _, mut rx, _) = make_chatwidget_manual_with_sender().await;
    app.chat_widget = chat;
    app.app_server_target = AppServerTarget::Remote {
        endpoint: crate::RemoteAppServerEndpoint::WebSocket {
            websocket_url: "ws://example.test:1234".into(),
            auth_token: None,
        },
    };
    app.chat_widget.remote_connection = Some(RemoteConnectionStatus {
        address: "ws://example.test:1234".into(),
        version: Some("v0.153.0".into()),
        is_local_daemon: false,
        is_managed_daemon: false,
    });
    app.open_daemon_menu(/*policy_error*/ None);
    insta::assert_snapshot!(
        "daemon_remote_guidance",
        render_bottom_popup(&app.chat_widget, /*width*/ 80)
    );
    app.chat_widget.handle_key_event(KeyCode::Enter.into());
    assert!(rx.try_recv().is_err());
    assert_eq!(app.pending_update_action, None);
}

#[tokio::test]
async fn managed_policy_removes_daemon_update_actions() {
    let mut app = make_test_app().await;
    app.daemon_cli_executable =
        Some(AbsolutePathBuf::from_absolute_path(std::env::current_exe().unwrap()).unwrap());
    app.open_daemon_menu(Some(
        "Daemon updates are disabled by managed policy (features.daemon_updates = false).",
    ));
    insta::assert_snapshot!(
        "daemon_updates_disabled",
        render_bottom_popup(&app.chat_widget, /*width*/ 80)
    );
}
