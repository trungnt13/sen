//! Exercise session ownership in an isolated process so global terminal modes cannot race tests.

#![cfg(unix)]

use super::MouseCapture;
use super::TuiEvent;
use crate::history_cell::HistoryCell;
use crate::history_cell::PlainHistoryCell;
use crate::pager_overlay::Overlay;
use crate::terminal_capabilities::images::ImageProtocol;
use crate::terminal_capabilities::images::ImageSupport;
use crate::terminal_capabilities::images::UnsupportedImageReason;
use crate::transcript_view::TranscriptView;
use crossterm::event::KeyCode;
use crossterm::event::KeyEvent;
use crossterm::event::KeyModifiers;
use crossterm::event::MouseButton;
use crossterm::event::MouseEvent;
use crossterm::event::MouseEventKind;
use pretty_assertions::assert_eq;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::layout::Size;
use std::process::Command;
use std::sync::Arc;

const CHILD_ENV: &str = "CODEX_TUI_OWNED_SCREEN_CHILD";

#[test]
fn owned_screen_preserves_inline_viewport_across_overlay_handoff_and_resume() {
    let output = Command::new(std::env::current_exe().expect("test binary"))
        .args([
            "--exact",
            "tui::owned_screen_tests::owned_screen_lifecycle_child",
            "--ignored",
            "--nocapture",
        ])
        .env(CHILD_ENV, "1")
        .env("TERM_PROGRAM", "kitty")
        .env("CODEX_TUI_DISABLE_KEYBOARD_ENHANCEMENT", "0")
        .env_remove("TMUX")
        .env_remove("TMUX_PANE")
        .output()
        .expect("run isolated owned-screen child");
    assert!(
        output.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let reports: Vec<_> = stdout.match_indices("\x1b[=8;2u").collect();
    assert_eq!(reports.len(), 2);
    let between_reports = &stdout[reports[0].0..reports[1].0];
    assert!(between_reports.contains("\x1b[=8;3u\x1b[?1049h"));
    assert!(between_reports.contains("\x1b[>7u"));

    let mut terminal = vt100::Parser::new(
        /*rows*/ 24, /*cols*/ 80, /*scrollback_len*/ 0,
    );
    terminal.process(&output.stdout);
    assert_eq!(
        (
            terminal.screen().alternate_screen(),
            terminal.screen().mouse_protocol_mode()
        ),
        (false, vt100::MouseProtocolMode::None),
    );
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "spawned by the owned-screen lifecycle test"]
async fn owned_screen_lifecycle_child() {
    if std::env::var_os(CHILD_ENV).is_none() {
        return;
    }
    let mut tui = super::test_support::make_test_tui().expect("test tui");
    let inline = Rect::new(
        /*x*/ 0, /*y*/ 4, /*width*/ 80, /*height*/ 5,
    );
    tui.terminal.set_viewport_area(inline);
    tui.set_alt_screen_enabled(/*enabled*/ false);
    tui.set_owned_screen(/*owned*/ true).expect("honor no-alt");
    tui.set_mouse_capture(MouseCapture::Enabled)
        .expect("no-alt overlay");
    tui.set_mouse_capture(MouseCapture::Inherit)
        .expect("close no-alt overlay");
    assert_eq!(
        (
            tui.is_owned_screen(),
            tui.is_alt_screen_active(),
            tui.terminal.viewport_area
        ),
        (false, false, inline),
    );

    let mut pager = Overlay::new_static_with_lines(
        vec!["static pager".into()],
        "DETAILS".to_string(),
        crate::keymap::RuntimeKeymap::defaults().pager.clone(),
    );
    pager
        .handle_event(&mut tui, TuiEvent::FocusLost)
        .expect("request no-alt static input");
    assert!(tui.mouse_capture == MouseCapture::Disabled);
    assert!(!tui.is_alt_screen_active());
    pager
        .handle_event(
            &mut tui,
            TuiEvent::Key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE)),
        )
        .expect("close no-alt static pager");
    assert!(pager.is_done());
    assert!(tui.mouse_capture == MouseCapture::Inherit);
    assert_eq!(tui.terminal.viewport_area, inline);

    tui.set_alt_screen_enabled(/*enabled*/ true);
    // A startup overlay may already hold the alternate screen when App selects ownership.
    tui.enter_alt_screen().expect("startup overlay");
    tui.set_mouse_capture(MouseCapture::Enabled)
        .expect("nested transcript input");
    // A wheel report can beat the cleanup draw after capture is disabled.
    let area = Rect::new(
        /*x*/ 0, /*y*/ 0, /*width*/ 20, /*height*/ 4,
    );
    let cells: Vec<Arc<dyn HistoryCell>> = vec![Arc::new(PlainHistoryCell::new(
        (0..10).map(|row| format!("row {row}").into()).collect(),
    ))];
    let screen = &super::ALTERNATE_SCREEN;
    let policy = screen.mouse_policy();
    for row in [1, area.bottom()] {
        let mut view = TranscriptView::default();
        view.render(area, &mut Buffer::empty(area), &cells);
        let press = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 1,
            row: 1,
            modifiers: KeyModifiers::NONE,
        };
        view.handle_mouse(press, &cells);
        assert!(view.has_pending_latest_selection());
        screen.set_mouse_policy(crate::terminal_capabilities::MouseCapture::Disabled);
        let wheel = MouseEvent {
            kind: MouseEventKind::ScrollUp,
            row,
            ..press
        };
        view.handle_mouse(wheel, &cells);
        assert!(!view.has_active_interaction());
        assert_eq!(view.is_following(), row == area.bottom());
        screen.set_mouse_policy(policy);
    }
    tui.leave_alt_screen_for_handoff()
        .expect("yield transcript to editor");
    assert!(tui.mouse_capture == MouseCapture::Enabled);
    tui.enter_alt_screen()
        .expect("restore transcript after editor");
    tui.set_mouse_capture(MouseCapture::Inherit)
        .expect("return to picker input");
    assert!(tui.is_alt_screen_active());
    let mut pager = Overlay::new_static_with_lines(
        vec!["static pager".into()],
        "DETAILS".to_string(),
        crate::keymap::RuntimeKeymap::defaults().pager.clone(),
    );
    pager
        .handle_event(&mut tui, TuiEvent::FocusLost)
        .expect("request native static input");
    assert!(tui.mouse_capture == MouseCapture::Disabled);
    tui.leave_alt_screen_for_handoff()
        .expect("yield static pager to editor");
    assert!(tui.mouse_capture == MouseCapture::Disabled);
    assert_eq!(tui.terminal.viewport_area, inline);
    tui.enter_alt_screen().expect("restore static pager");
    super::ALTERNATE_SCREEN
        .leave(tui.terminal.backend_mut())
        .expect("suspend static pager");
    super::job_control::PreparedResumeAction::RestoreAltScreen
        .apply(&mut tui, Size::new(/*width*/ 80, /*height*/ 24))
        .expect("resume static pager");
    pager
        .handle_event(
            &mut tui,
            TuiEvent::Key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE)),
        )
        .expect("close static pager back to picker");
    assert!(pager.is_done());
    assert!(tui.mouse_capture == MouseCapture::Inherit);
    assert!(tui.is_alt_screen_active());
    tui.set_owned_screen(/*owned*/ true)
        .expect("promote overlay");
    let owned = Rect::from(Size::new(/*width*/ 80, /*height*/ 24));
    for _ in 0..2 {
        tui.enter_alt_screen().expect("open overlay");
        tui.leave_alt_screen().expect("close overlay");
        assert_eq!(
            (
                tui.is_owned_screen(),
                tui.is_alt_screen_active(),
                tui.terminal.viewport_area,
                tui.alt_saved_viewport,
            ),
            (true, true, owned, Some(inline)),
        );
    }

    tui.leave_alt_screen_for_handoff().expect("yield to editor");
    assert_eq!(
        (
            tui.is_owned_screen(),
            tui.is_alt_screen_active(),
            tui.terminal.viewport_area,
            tui.alt_saved_viewport,
        ),
        (true, false, inline, None),
    );
    tui.enter_alt_screen().expect("return from editor");
    // Suspension leaves the real screen while retaining the session's ownership and viewport.
    super::ALTERNATE_SCREEN
        .leave(tui.terminal.backend_mut())
        .expect("suspend screen");
    // The app can enable reporting on the main screen before the resumed draw.
    tui.enhanced_keys_supported = true;
    super::keyboard_modes::set_reports_key_releases(/*reports*/ false);
    tui.set_shortcut_guide_keyboard_mode(/*enabled*/ true);
    assert!(!tui.shortcut_guide_reports_modifier_keys);
    super::keyboard_modes::enable_keyboard_enhancement(tui.terminal.backend_mut());
    tui.set_shortcut_guide_keyboard_mode(/*enabled*/ true);
    assert!(tui.shortcut_guide_reports_modifier_keys);
    let resumed = Size::new(/*width*/ 100, /*height*/ 30);
    super::job_control::PreparedResumeAction::RestoreAltScreen
        .apply(&mut tui, resumed)
        .expect("resume owned screen");
    assert_eq!(
        (
            tui.is_owned_screen(),
            tui.terminal.viewport_area,
            tui.alt_saved_viewport
        ),
        (true, Rect::from(resumed), Some(inline)),
    );
    tui.set_alt_screen_enabled(/*enabled*/ false);
    assert_eq!(
        (
            tui.is_owned_screen(),
            tui.is_alt_screen_active(),
            tui.terminal.viewport_area,
            tui.alt_saved_viewport,
        ),
        (false, false, inline, None),
    );
    // Exercise direct owned entry as well as promotion of an existing overlay.
    tui.set_alt_screen_enabled(/*enabled*/ true);
    tui.set_owned_screen(/*owned*/ true)
        .expect("own session screen");
    tui.set_owned_screen(/*owned*/ false)
        .expect("release session screen");
    assert_eq!(tui.terminal.viewport_area, inline);

    // Resuming inline must still purge the old rows before replaying history.
    tui.queue_history_replay(Vec::new(), super::HistoryLineWrapPolicy::PreWrap);
    super::job_control::PreparedResumeAction::RealignViewport(Rect::default())
        .apply(&mut tui, resumed)
        .expect("resume inline");
    tui.apply_deferred_clear().expect("clear before replay");
    assert_eq!(tui.terminal.viewport_area, Rect { y: 0, ..inline });

    // A fresh fullscreen launch defers terminal entry until its first frame.
    tui.terminal.virtual_image_base = Some(0x80_0100);
    let support = ImageSupport::Unsupported(UnsupportedImageReason::RequiresVirtualPlacement);
    tui.prepare_owned_screen(/*owned*/ true)
        .expect("prepare fullscreen");
    assert_eq!(support.protocol(), Some(ImageProtocol::Kitty));
    tui.set_owned_screen(/*owned*/ false)
        .expect("return to scrollback");
    assert_eq!(support.protocol(), None);
}
