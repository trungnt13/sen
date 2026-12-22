//! Read-only context audit for the selected thread. The server owns the projection.

use super::App;
use crate::app_event::AppEvent;
use crate::app_server_session::AppServerSession;
use crate::backend_id::ThreadKey;
use crate::bottom_pane::SelectionItem;
use crate::bottom_pane::SelectionViewParams;
use crate::key_hint;
use crate::pager_overlay::Overlay;
use crate::pager_overlay::PagerAction;
use crate::pager_overlay::StaticOverlay;
use crate::tui::Tui;
use codex_app_server_client::AppServerRequestHandle;
use codex_app_server_protocol::ClientRequest;
use codex_app_server_protocol::ContextAuditSection;
use codex_app_server_protocol::RequestId;
use codex_app_server_protocol::ThreadContextAuditParams;
use codex_app_server_protocol::ThreadContextAuditResponse;
use codex_protocol::ThreadId;
use codex_utils_cli::sanitize_terminal_text;
use crossterm::event::KeyCode;
use ratatui::text::Text;
use tokio::sync::watch;
use uuid::Uuid;

pub(crate) const MENU: &str = "context_audit";
pub(crate) const LOADING: &str = "context_audit_loading";

fn section_name(section: ContextAuditSection) -> &'static str {
    match section {
        ContextAuditSection::Instructions => "Instructions",
        ContextAuditSection::Memento => "Memento",
        ContextAuditSection::Board => "Board",
        ContextAuditSection::Context => "Context",
        ContextAuditSection::Counts => "Counts",
    }
}

#[derive(Debug)]
pub(crate) struct Page {
    thread: ThreadKey,
    section: ContextAuditSection,
    cursor: Option<String>,
}

#[derive(Debug)]
pub(crate) enum Event {
    Open,
    Load(Page),
    Loaded {
        page: Page,
        dismissed: watch::Receiver<()>,
        result: Result<ThreadContextAuditResponse, String>,
    },
    RefreshCounts {
        thread_id: ThreadId,
        request_id: Uuid,
    },
    CountsLoaded {
        thread_id: ThreadId,
        request_id: Uuid,
        text: String,
    },
}

pub(super) fn handle(app: &mut App, tui: &mut Tui, server: &AppServerSession, event: Event) {
    match event {
        Event::Open => {
            let Some(thread) = app.thread_views.current_key() else {
                app.chat_widget.show_selection_view(SelectionViewParams {
                    title: Some("Context audit".into()),
                    subtitle: Some("No active thread to inspect.".into()),
                    ..Default::default()
                });
                return;
            };
            app.chat_widget.show_selection_view(SelectionViewParams {
                view_id: Some(MENU),
                allow_input_when_disconnected: true,
                title: Some("Context audit".into()),
                subtitle: Some("Read-only inspection of the current thread".into()),
                items: [
                    ContextAuditSection::Instructions,
                    ContextAuditSection::Memento,
                    ContextAuditSection::Board,
                    ContextAuditSection::Context,
                ]
                .into_iter()
                .map(|section| SelectionItem {
                    name: section_name(section).into(),
                    actions: vec![Box::new(move |tx| {
                        tx.send(AppEvent::ContextAudit(Event::Load(Page {
                            thread,
                            section,
                            cursor: None,
                        })));
                    })],
                    ..Default::default()
                })
                .collect(),
                ..Default::default()
            });
        }
        Event::Load(page) => {
            if app.thread_views.current_key() != Some(page.thread)
                || page.thread.backend_id != server.backend_id()
                || app.overlay.is_some()
                || !app.chat_widget.active_view_is(MENU)
            {
                return;
            }
            // A request belongs to this loading view, even if a new load uses the same ID.
            let (dismiss, mut dismissed) = watch::channel(());
            app.chat_widget.show_selection_view(SelectionViewParams {
                view_id: Some(LOADING),
                allow_input_when_disconnected: true,
                title: Some(format!("Loading {}…", section_name(page.section))),
                on_cancel: Some(Box::new(move |_| {
                    dismiss.send_replace(());
                })),
                ..Default::default()
            });
            let handle = server.request_handle();
            let offline = app.reconnect.offline;
            let supported = server.supports_context_audit();
            let tx = app.chat_widget.event_sender().clone();
            let params = ThreadContextAuditParams {
                thread_id: page.thread.thread_id.to_string(),
                section: page.section,
                cursor: page.cursor.clone(),
            };
            tokio::spawn(async move {
                let result = if offline {
                    Err("Reconnect to the app server to inspect context.".into())
                } else if !supported {
                    Err("This server does not support context audit.".into())
                } else {
                    tokio::select! {
                        _ = dismissed.changed() => return,
                        result = read(&handle, params, Uuid::new_v4()) => result,
                    }
                };
                tx.send(AppEvent::ContextAudit(Event::Loaded {
                    page,
                    dismissed,
                    result,
                }));
            });
        }
        Event::Loaded {
            page,
            dismissed,
            result,
        } => {
            if !matches!(dismissed.has_changed(), Ok(false)) {
                return;
            }
            let show = app.thread_views.current_key() == Some(page.thread)
                && server.backend_id() == page.thread.backend_id
                && app.overlay.is_none()
                && app.chat_widget.active_view_is(LOADING);
            app.chat_widget.dismiss_view_by_id(LOADING);
            if !show || !app.chat_widget.active_view_is(MENU) {
                return;
            }
            let (body, next_cursor) = match result {
                Ok(response) if response.data.is_empty() => {
                    ("No records on this page.".into(), response.next_cursor)
                }
                Ok(response) => (response.data.join("\n"), response.next_cursor),
                Err(error) => (format!("Context audit unavailable: {error}"), None),
            };
            let mut pager = StaticOverlay::with_title(
                Text::from(sanitize_terminal_text(body.into()).into_owned()).lines,
                format!("Context audit · {}", section_name(page.section)),
                app.keymap.pager.clone(),
            );
            if let Some(cursor) = next_cursor {
                let tx = app.chat_widget.event_sender().clone();
                pager.action = Some(PagerAction {
                    key: key_hint::plain(KeyCode::Enter),
                    label: "Next page",
                    run: Box::new(move || {
                        tx.send(AppEvent::ContextAudit(Event::Load(Page {
                            cursor: Some(cursor),
                            ..page
                        })));
                    }),
                });
            }
            let _ = tui.enter_alt_screen();
            app.overlay = Some(Overlay::Static(pager));
            tui.frame_requester().schedule_frame();
        }
        Event::RefreshCounts {
            thread_id,
            request_id,
        } => {
            if !app
                .chat_widget
                .is_memento_count_request(thread_id, request_id)
            {
                return;
            }
            let tx = app.chat_widget.event_sender().clone();
            let connected = server.supports_context_audit()
                && !app.reconnect.offline
                && app.thread_views.current_key() == Some(server.backend_id().thread(thread_id));
            let handle = server.request_handle();
            tokio::spawn(async move {
                let counts = if connected {
                    read(
                        &handle,
                        ThreadContextAuditParams {
                            thread_id: thread_id.to_string(),
                            section: ContextAuditSection::Counts,
                            cursor: None,
                        },
                        request_id,
                    )
                    .await
                    .ok()
                } else {
                    None
                };
                let counts = counts.unwrap_or_default();
                let partial = if counts.data.is_empty() { "" } else { "*" };
                let format_count = |count: Option<u64>| {
                    count.map_or_else(|| "?".into(), |count| count.to_string())
                };
                let c = format_count(counts.checkpoints);
                let r = format_count(counts.resets);
                let s = format_count(counts.summaries);
                tx.send(AppEvent::ContextAudit(Event::CountsLoaded {
                    thread_id,
                    request_id,
                    text: format!("C{c}·R{r}·S{s}{partial}"),
                }));
            });
        }
        Event::CountsLoaded {
            thread_id,
            request_id,
            text,
        } => {
            app.chat_widget
                .finish_memento_count_request(thread_id, request_id, text);
        }
    }
}

#[tracing::instrument(level = "debug", skip_all)]
async fn read(
    handle: &AppServerRequestHandle,
    params: ThreadContextAuditParams,
    request_id: Uuid,
) -> Result<ThreadContextAuditResponse, String> {
    handle
        .request_typed(ClientRequest::ThreadContextAudit {
            request_id: RequestId::String(request_id.to_string()),
            params,
        })
        .await
        .map_err(|error| error.to_string())
}
