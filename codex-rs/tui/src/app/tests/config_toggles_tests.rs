#![cfg(test)]

//! Hold completions across focus and connection changes while recording the actual writes.

use super::session_lifecycle_requests::recorded_params;
use super::session_lifecycle_requests::start_recording_remote_app_server;
use super::view_routing_tests::widget;
use super::*;
use crate::app::agents_overview::tests::overview_session_stub;
use crate::app::thread_views::ThreadView;
use crate::backend_id::ThreadKey;
use codex_app_server_client::CloudCommand;
use codex_app_server_client::RequestResult;
use pretty_assertions::assert_eq;
use serde_json::json;
use std::io::Result as IoResult;
use tokio::sync::mpsc::Receiver;
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::time::timeout;

fn plugin_toggle(cwd: &Path, enabled: bool) -> AppEvent {
    AppEvent::SetPluginEnabled {
        cwd: cwd.to_owned(),
        plugin_id: "docs@local".into(),
        enabled,
    }
}

fn select_editor(app: &mut App, tui: &mut tui::Tui, key: ThreadKey) {
    let placeholder = ThreadView::new(widget(app, tui));
    let view = match app.thread_views.get_mut(key) {
        Some(parked) => std::mem::replace(parked, placeholder),
        None => placeholder,
    };
    view.chat_widget.view_id().set_parked_key(/*key*/ None);
    let previous_key = app.thread_views.current_key();
    let previous = std::mem::replace(app.thread_views.current_mut(), view);
    app.app_server_backend_id = Some(key.backend_id);
    app.bind_thread_view(Some(key.thread_id));
    if let Some(previous_key) = previous_key {
        app.thread_views.insert(previous_key, previous);
    }
}

async fn next_toggle(app: &mut App, events: &mut UnboundedReceiver<AppEvent>) -> Result<AppEvent> {
    loop {
        let event = timeout(
            Duration::from_secs(/*secs*/ 10),
            app.saved_openings.next_event(events),
        )
        .await?
        .unwrap();
        if matches!(&event, AppEvent::BackendCompletion { event, .. }
            if matches!(event.as_ref(), AppEvent::ConfigToggleSaved(_)))
        {
            return Ok(event);
        }
    }
}

async fn finish(
    app: &mut App,
    tui: &mut tui::Tui,
    server: &mut AppServerSession,
    events: &mut UnboundedReceiver<AppEvent>,
) -> Result<()> {
    let event = next_toggle(app, events).await?;
    let event = app.accept_backend_completion(event).unwrap();
    app.handle_event(tui, server, event).await?;
    Ok(())
}

#[tokio::test]
async fn queued_toggles_stay_on_their_connection_across_backend_switches() -> Result<()> {
    let (mut app, mut tui, mut events) = Box::pin(make_routed_test_app()).await?;
    let other = make_test_app().await;
    let (mut a, requests_a, proxy_a) = start_recording_remote_app_server(&app.config).await?;
    let (mut b, requests_b, proxy_b) = start_recording_remote_app_server(&other.config).await?;
    let first = a.backend_id().thread(ThreadId::new());
    let second = b.backend_id().thread(ThreadId::new());
    app.backend_event_generations
        .insert(first.backend_id, Uuid::new_v4());
    select_editor(&mut app, &mut tui, first);
    let cwd = app.config.cwd.to_path_buf();
    let plugin = |enabled| plugin_toggle(&cwd, enabled);
    let hook = |enabled: bool| AppEvent::SetHookEnabled {
        key: "docs@local".into(),
        enabled,
    };

    let toggles: [&dyn Fn(bool) -> AppEvent; 2] = [&plugin, &hook];
    for toggle in toggles {
        for enabled in [true, false] {
            app.handle_event(&mut tui, &mut a, toggle(enabled)).await?;
        }
        let saved_a = next_toggle(&mut app, &mut events).await?;
        select_editor(&mut app, &mut tui, second);

        // The same key on B is independent. Its last toggle matches the in-flight write.
        for enabled in [true, false, true] {
            app.handle_event(&mut tui, &mut b, toggle(enabled)).await?;
        }
        let saved_b = next_toggle(&mut app, &mut events).await?;
        for event in [saved_a, saved_b] {
            let event = app.accept_backend_completion(event).unwrap();
            app.handle_event(&mut tui, &mut b, event).await?;
        }
        finish(&mut app, &mut tui, &mut b, &mut events).await?;
        assert!(app.pending_toggles.is_empty());
        select_editor(&mut app, &mut tui, first);
    }
    let batch = |path: &str, value: serde_json::Value| {
        json!({
            "edits": [{"keyPath": path, "value": value, "mergeStrategy": "upsert"}],
            "reloadUserConfig": true, "filePath": null, "expectedVersion": null
        })
    };
    let [plugin_on, plugin_off] =
        [true, false].map(|enabled| batch("plugins.docs@local", json!({"enabled": enabled})));
    let [hook_on, hook_off] = [true, false]
        .map(|enabled| batch("hooks.state", json!({"docs@local": {"enabled": enabled}})));
    let writes = |requests| recorded_params(requests, "config/batchWrite");
    assert_eq!(
        writes(&requests_a),
        [plugin_on.clone(), plugin_off, hook_on.clone(), hook_off]
    );
    assert_eq!(writes(&requests_b), [plugin_on, hook_on]);
    a.shutdown().await?;
    b.shutdown().await?;
    proxy_a.await??;
    proxy_b.await??;
    Ok(())
}

fn open_picker(app: &mut App, enabled: bool) -> Result<()> {
    let cwd = app.config.cwd.to_path_buf();
    let response = serde_json::from_value(json!({"marketplaces": [{
        "name": "local", "path": cwd, "plugins": [{
            "id": "docs@local", "name": "docs", "source": {"type": "local", "path": cwd},
            "installed": true, "enabled": enabled, "installPolicy": "AVAILABLE", "authPolicy": "ON_INSTALL"
        }]
    }]}))?;
    app.chat_widget.open_plugins_list(cwd, response);
    Ok(())
}

fn assert_picker(app: &App, expected: &str) {
    let popup = render_bottom_popup(&app.chat_widget, /*width*/ 100);
    assert!(popup.contains(expected), "{popup}");
}

async fn reply(rx: &mut Receiver<CloudCommand>, result: IoResult<RequestResult>) -> Result<()> {
    let request = timeout(Duration::from_secs(/*secs*/ 5), rx.recv())
        .await?
        .unwrap();
    request.response.send(result).unwrap();
    Ok(())
}

fn rejection() -> IoResult<RequestResult> {
    Ok(Err(JSONRPCErrorError {
        code: -32600,
        message: "write failed".into(),
        data: Some(json!({"detail": "opaque server data"})),
    }))
}

#[tokio::test]
async fn queued_plugin_toggles_follow_the_live_connection_and_latest_tab_press() -> Result<()> {
    let (mut app, mut tui, old_events) = Box::pin(make_routed_test_app()).await?;
    let owner = app.thread_views.selected_backend_id();
    let peer = crate::backend_id::BackendId::new();
    app.backend_event_generations.insert(peer, Uuid::new_v4());
    let session = || overview_session_stub(owner, crate::ThreadParamsMode::Cloud);
    let (mut server, mut commands, _notifications) = session();
    let cwd = app.config.cwd.to_path_buf();

    for enabled in [true, false, true] {
        app.handle_event(&mut tui, &mut server, plugin_toggle(&cwd, enabled))
            .await?;
    }

    // The final value matches the first write. A failure still requires one retry.
    reply(&mut commands, rejection()).await?;
    // A peer reconnects with the first reply buffered. Both it and the retry must survive.
    let (tx, mut events) = mpsc::unbounded_channel();
    app.app_event_tx = app.app_event_tx.new_scope(tx);
    drop(old_events);
    finish(&mut app, &mut tui, &mut server, &mut events).await?;
    reply(&mut commands, rejection()).await?;
    let stale = next_toggle(&mut app, &mut events).await?;
    app.chat_widget = widget(&app, &mut tui);

    app.disconnect_backend(owner);
    app.cancel_dynamic_tools_for_backend(owner);
    let (mut server, mut commands, _notifications) = session();
    let original = owner.thread(ThreadId::new());
    select_editor(&mut app, &mut tui, original);
    app.configure_test_thread_quiet(original.thread_id);
    let sibling = owner.thread(ThreadId::new());
    for enabled in [false, true] {
        app.handle_event(&mut tui, &mut server, plugin_toggle(&cwd, enabled))
            .await?;
    }
    assert!(app.accept_backend_completion(stale).is_none());
    select_editor(&mut app, &mut tui, sibling);

    let receipt = json!({"status": "ok", "version": "1", "filePath": cwd.join("config.toml")});
    open_picker(&mut app, /*enabled*/ true)?;
    assert_picker(&app, "› [*] docs");
    reply(&mut commands, Ok(Ok(receipt.clone()))).await?;
    finish(&mut app, &mut tui, &mut server, &mut events).await?;
    assert_picker(&app, "› [ ] docs");

    // Reopen the original picker with a confirmed disable and a pending enable.
    select_editor(&mut app, &mut tui, original);
    open_picker(&mut app, /*enabled*/ false)?;
    assert_picker(&app, "Tab to disable");
    while events.try_recv().is_ok() {}
    assert!(app.can_read_terminal_after_thread_switch(&tui, &events));
    app.chat_widget
        .handle_key_event(KeyEvent::from(KeyCode::Tab));
    assert!(!app.can_read_terminal_after_thread_switch(&tui, &events));
    app.handle_event(&mut tui, &mut server, events.try_recv()?)
        .await?;
    assert_picker(&app, "› [ ] docs");

    // The enable rejection must give way to the disable queued by Tab.
    reply(&mut commands, rejection()).await?;
    finish(&mut app, &mut tui, &mut server, &mut events).await?;
    assert!(events.is_empty());
    reply(&mut commands, Ok(Ok(receipt))).await?;
    finish(&mut app, &mut tui, &mut server, &mut events).await?;
    assert!(app.pending_toggles.is_empty());
    assert_picker(&app, "› [ ] docs");
    Ok(())
}

#[tokio::test]
async fn overridden_enable_and_failed_disable_leave_the_plugin_disabled() -> Result<()> {
    let (mut app, mut tui, mut events) = Box::pin(make_routed_test_app()).await?;
    let owner = app.thread_views.selected_backend_id();
    app.backend_event_generations.insert(owner, Uuid::new_v4());
    let (mut server, mut commands, _notifications) =
        overview_session_stub(owner, crate::ThreadParamsMode::Cloud);
    let original = owner.thread(ThreadId::new());
    let sibling = owner.thread(ThreadId::new());
    select_editor(&mut app, &mut tui, original);
    app.configure_test_thread_quiet(original.thread_id);
    let editor = app.chat_widget.view_id().clone();
    let cwd = app.config.cwd.to_path_buf();
    open_picker(&mut app, /*enabled*/ false)?;
    let overridden = json!({
        "status": "okOverridden", "version": "2", "filePath": cwd.join("config.toml"),
        "overriddenMetadata": {
            "message": "CLI override", "effectiveValue": {"enabled": false},
            "overridingLayer": {"name": {"type": "sessionFlags"}, "version": "1"}
        }
    });
    let mut messages = Vec::new();
    for failure in [
        rejection(),
        Err(std::io::Error::other("connection closed")),
        Ok(Ok(json!({}))),
    ] {
        for enabled in [true, false] {
            app.handle_event(&mut tui, &mut server, plugin_toggle(&cwd, enabled))
                .await?;
        }
        reply(&mut commands, Ok(Ok(overridden.clone()))).await?;
        finish(&mut app, &mut tui, &mut server, &mut events).await?;
        select_editor(&mut app, &mut tui, sibling);
        reply(&mut commands, failure).await?;
        finish(&mut app, &mut tui, &mut server, &mut events).await?;
        while let Ok(event) = events.try_recv() {
            if let AppEvent::ThreadViewEvent { view_id, event } = event
                && let AppEvent::InsertHistoryCell(cell) = *event
            {
                assert_eq!(view_id, editor);
                messages.push(lines_to_single_string(&cell.display_lines(/*width*/ 200)));
            }
        }
        assert!(app.pending_toggles.is_empty());
        select_editor(&mut app, &mut tui, original);
        assert_picker(&app, "› [ ] docs");
    }
    insta::assert_snapshot!(messages.join("\n"), @r"
    ■ Failed to update plugin config for docs@local: write failed
    ■ Failed to update plugin config for docs@local: config/batchWrite transport error: connection closed
    ■ Failed to update plugin config for docs@local: config/batchWrite response decode error: missing field `status`
    ");
    Ok(())
}
