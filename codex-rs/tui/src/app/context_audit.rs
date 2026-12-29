//! Memento inspection for the selected thread. The server owns the projection.

use super::App;
use crate::app_event::AppEvent;
use crate::app_server_session::AppServerSession;
use crate::bottom_pane::SelectionItem;
use crate::bottom_pane::SelectionViewParams;
use crate::key_hint;
use crate::pager_overlay::Overlay;
use crate::pager_overlay::PagerAction;
use crate::pager_overlay::StaticOverlay;
use crate::tui::Tui;
use codex_app_server_protocol::ClientRequest;
use codex_app_server_protocol::ContextAuditSection as Section;
use codex_app_server_protocol::ThreadContextAuditParams as Params;
use codex_app_server_protocol::ThreadContextAuditResponse as Response;
use codex_protocol::ThreadId;
use codex_utils_cli::sanitize_terminal_text;
use crossterm::event::KeyCode;
use ratatui::text::Text;
use tokio::sync::watch;

pub(crate) const MENU: &str = "context_audit";
pub(crate) const LOADING: &str = "context_audit_loading";

#[derive(Debug)]
pub(crate) enum Event {
    Page(Params),
    Counts(ThreadId, watch::Receiver<()>),
    Loaded {
        params: Params,
        dismissed: watch::Receiver<()>,
        result: Result<Response, String>,
    },
}

pub(crate) fn menu(thread: Option<ThreadId>) -> SelectionViewParams {
    let Some(thread) = thread else {
        return super::provider::load_error("Memento", "No active thread to inspect.".into());
    };
    let item = |section| {
        let params = Params {
            thread_id: thread.to_string(),
            section,
            cursor: None,
        };
        SelectionItem {
            name: section_label(section).into(),
            actions: vec![Box::new(move |tx| {
                tx.send(AppEvent::ContextAudit(Event::Page(params.clone())))
            })],
            ..Default::default()
        }
    };
    SelectionViewParams {
        view_id: Some(MENU),
        allow_input_when_disconnected: true,
        title: Some("Memento".into()),
        subtitle: Some("Read-only inspection of the current thread".into()),
        items: [
            Section::Instructions,
            Section::Memento,
            Section::Board,
            Section::Context,
        ]
        .map(item)
        .into(),
        ..Default::default()
    }
}

fn section_label(section: Section) -> &'static str {
    match section {
        Section::Instructions => "Instructions",
        Section::Memento => "Saved notes",
        Section::Board => "Board",
        Section::Context => "Context",
        Section::Counts => "Counts",
    }
}

pub(super) fn handle(app: &mut App, tui: &mut Tui, server: &mut AppServerSession, event: Event) {
    let (params, mut dismissed) = match event {
        Event::Page(params) => {
            if app.overlay.is_some()
                || !app.chat_widget.active_view_is(MENU)
                || !is_current(app, server, &params)
            {
                return;
            }
            let title = format!("Loading {}…", section_label(params.section));
            let (view, dismissed) = super::provider::progress(LOADING, &title);
            app.chat_widget.show_selection_view(view);
            (params, dismissed)
        }
        Event::Counts(thread, dismissed) => (
            Params {
                thread_id: thread.to_string(),
                section: Section::Counts,
                cursor: None,
            },
            dismissed,
        ),
        Event::Loaded {
            mut params,
            dismissed,
            result,
        } => {
            if !matches!(dismissed.has_changed(), Ok(false)) {
                return;
            }
            if params.section == Section::Counts {
                app.chat_widget
                    .show_memento_counts(result.unwrap_or_default());
                return;
            }
            let visible = app.overlay.is_none() && app.chat_widget.active_view_is(LOADING);
            app.chat_widget.dismiss_view_by_id(LOADING);
            if !visible
                || !app.chat_widget.active_view_is(MENU)
                || !is_current(app, server, &params)
            {
                return;
            }
            let (body, next) = match result {
                Ok(response) if response.data.is_empty() => {
                    ("No records on this page.".into(), response.next_cursor)
                }
                Ok(response) => (response.data.join("\n"), response.next_cursor),
                Err(error) => (format!("Memento inspection unavailable: {error}"), None),
            };
            let mut pager = StaticOverlay::with_title(
                Text::from(sanitize_terminal_text(body.into()).into_owned()).lines,
                format!("Memento · {}", section_label(params.section)),
                app.keymap.pager.clone(),
            );
            if let Some(cursor) = next {
                params.cursor = Some(cursor);
                let tx = app.chat_widget.event_sender().clone();
                pager.action = Some(PagerAction {
                    key: key_hint::plain(KeyCode::Enter),
                    label: "Next page",
                    run: Box::new(move || tx.send(AppEvent::ContextAudit(Event::Page(params)))),
                });
            }
            let _ = tui.enter_alt_screen();
            app.overlay = Some(Overlay::Static(pager));
            tui.frame_requester().schedule_frame();
            return;
        }
    };

    if !matches!(dismissed.has_changed(), Ok(false)) {
        return;
    }
    let unavailable = if app.reconnect.offline {
        Some("Reconnect to the app server to inspect context.")
    } else if !server.supports_context_audit() {
        Some("This server does not support Memento inspection.")
    } else {
        None
    };
    let tx = app.chat_widget.event_sender().clone();
    let handle = server.request_handle();
    let request_id = server.next_request_id();
    tokio::spawn(async move {
        let result = if let Some(error) = unavailable {
            Err(error.to_owned())
        } else {
            tokio::select! {
                _ = dismissed.changed() => return,
                result = handle.request_typed(ClientRequest::ThreadContextAudit {
                    request_id, params: params.clone(),
                }) => result.map_err(|error| error.to_string()),
            }
        };
        tx.send(AppEvent::ContextAudit(Event::Loaded {
            params,
            dismissed,
            result,
        }));
    });
}

fn is_current(app: &App, server: &AppServerSession, params: &Params) -> bool {
    app.thread_views.current_key().is_some_and(|key| {
        key.backend_id == server.backend_id() && key.thread_id.to_string() == params.thread_id
    })
}
