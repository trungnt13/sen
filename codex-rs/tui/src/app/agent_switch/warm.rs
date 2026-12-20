//! Keep the current view interactive until an already subscribed destination is ready.
//! Unlike a cold attachment, cancellation must never unsubscribe this channel.
use super::thread_attachment::SelectionSource;
use super::thread_attachment::WarmResult;
use super::*;
use codex_app_server_protocol::ThreadStatus;
use tokio_util::task::AbortOnDropHandle;

pub(super) struct WarmRead {
    store: std::sync::Weak<Mutex<ThreadEventStore>>,
    _task: AbortOnDropHandle<()>,
    stale: bool,
    refresh: Option<Refresh>,
}

// A resume emits these snapshots separately from its history response. They are
// routed normally for cancellation, but must also survive a successful rebase.
#[derive(Default)]
struct Refresh {
    // An uninterrupted active turn already owns its history and paging boundary.
    // In that case only the settings from resume are needed.
    live_turn: Option<String>,
    goal: Option<Box<ServerNotification>>,
    settings: Option<Box<codex_app_server_protocol::ThreadSettingsUpdatedNotification>>,
    name: Option<Option<String>>,
}

impl Switch {
    pub(in crate::app) fn observe(
        &mut self,
        owner: crate::backend_id::BackendId,
        id: ThreadId,
        notification: &ServerNotification,
    ) {
        let Some(read) = &mut self.warm else { return };
        if self.target.key() != (owner, id) || read.stale {
            return;
        }
        if let Some(refresh) = &mut read.refresh {
            match notification {
                ServerNotification::ThreadGoalUpdated(_)
                | ServerNotification::ThreadGoalCleared(_) => {
                    refresh.goal = Some(Box::new(notification.clone()))
                }
                // The shared history rebase retains usage for the latest turn.
                ServerNotification::ThreadTokenUsageUpdated(_) => {}
                // Resolutions update pending replay independently of the history snapshot.
                ServerNotification::ServerRequestResolved(_)
                    if matches!(self.destination, Destination::Approval(_)) => {}
                ServerNotification::ThreadSettingsUpdated(update) => {
                    refresh.settings = Some(Box::new(update.clone()));
                }
                ServerNotification::ThreadNameUpdated(update) => {
                    refresh.name = Some(update.thread_name.clone());
                }
                // Replacing history is unsafe after even one new delta. A live
                // refresh keeps the stream and needs only the lifecycle checks below.
                ServerNotification::ThreadReverted(_)
                | ServerNotification::ThreadDeleted(_)
                | ServerNotification::ThreadArchived(_)
                | ServerNotification::System1Updated(_) => read.stale = true,
                _ if refresh.live_turn.is_none() => read.stale = true,
                _ => {}
            }
        } else if matches!(
            notification,
            ServerNotification::ThreadSettingsUpdated(_)
                | ServerNotification::ThreadReadStateChanged(_)
        ) {
            read.stale = true;
        }
        if matches!(
            notification,
            ServerNotification::ThreadClosed(_)
                | ServerNotification::ThreadStarted(_)
                | ServerNotification::ThreadStatusChanged(
                    codex_app_server_protocol::ThreadStatusChangedNotification {
                        status: ThreadStatus::NotLoaded,
                        ..
                    }
                )
                | ServerNotification::TurnStarted(_)
                | ServerNotification::TurnCompleted(_)
        ) {
            read.stale = true;
        }
    }
}

impl App {
    pub(super) fn start_warm_read(&mut self, server: &mut AppServerSession, child: ThreadId) {
        let request = Uuid::new_v4();
        let store = Arc::downgrade(&self.threads.thread_event_channels[&child].store);
        let tx = self.saved_openings.tx.clone();
        let read = server.read_thread_metadata(child);
        let task = tokio::spawn(async move {
            tx.send(AppEvent::AgentSwitchPrepared {
                request,
                result: Box::new(WarmResult::Metadata(read.await)),
            });
        });
        let intent = self
            .saved_openings
            .agent
            .as_mut()
            .expect("pending selection");
        intent.request = Some(request);
        intent.warm = Some(WarmRead {
            store,
            _task: AbortOnDropHandle::new(task),
            stale: false,
            refresh: None,
        });
    }

    pub(in crate::app) async fn finish_warm_switch(
        &mut self,
        tui: &mut tui::Tui,
        server: &mut AppServerSession,
        request: Uuid,
        result: WarmResult,
    ) -> Result<()> {
        let Some(intent) = self
            .saved_openings
            .agent
            .as_ref()
            .filter(|s| s.request == Some(request))
        else {
            return Ok(());
        };
        let target = intent.target;
        let destination = intent.destination;
        let approval = matches!(destination, Destination::Approval(_));
        let hidden_link = matches!(intent.visibility, Some(AgentPickerThreadVisibility::Hidden));
        let child = target.child;
        let Some(read) = &intent.warm else {
            return Ok(());
        };
        let stale = read.stale;
        let refreshing = read.refresh.is_some();
        if server.backend_id() != target.backend_id
            || (approval && self.should_attach_live_thread_for_selection(child))
            || !self.wants_agent(tui, target, Some(request))
            || self.saved_openings.busy(target.backend_id.thread(child))
            || !self
                .threads
                .thread_event_channels
                .get(&child)
                .is_some_and(|channel| {
                    read.store.ptr_eq(&Arc::downgrade(&channel.store))
                        && if hidden_link {
                            channel.archived
                                && channel.attachment() == ThreadEventAttachment::ReplayOnly
                        } else {
                            !channel.archived && channel.attachment() == ThreadEventAttachment::Live
                        }
                })
            || !self.can_select_thread()
        {
            self.take_agent_switch();
            return Ok(());
        }
        if approval {
            // Keep the source prompt usable for retry instead of blocking on a
            // serialized second resume or handing focus to another request.
            let store = self.threads.thread_event_channels[&child]
                .store
                .lock()
                .await;
            let pending = self
                .chat_widget
                .approval_prompt()
                .is_some_and(|(_, request)| {
                    store.pending_interactive_replay.contains_approval(request)
                });
            drop(store);
            if !pending || (refreshing && stale) {
                self.take_agent_switch();
                return Ok(());
            }
        }
        // Do not overwrite a newer close, receipt or turn boundary with a delayed read.
        if stale && !refreshing {
            self.start_warm_read(server, child);
            return Ok(());
        }
        let result = match result {
            WarmResult::Metadata(Ok(response))
                if !hidden_link
                    && server.thread_params_mode()
                        != crate::app_server_session::ThreadParamsMode::Cloud
                    && let Some(refresh) = self
                        .warm_refresh(child, destination, &response.thread.status)
                        .await =>
            {
                // Validate ownership and liveness before issuing a resume on this connection.
                let mut view = server.attachment_view(child);
                // This channel already receives the stream. Preserve normal warm history
                // paging even if the server omitted the initial attachment cursors.
                view.attachment_subscribed = None;
                view.remember_read_state(child, response.read_state.clone());
                server.remember_read_state(child, response.read_state);
                self.apply_agent_liveness(child, Ok(response.thread));
                let settings = self.local_settings.clone();
                let config = self.config.clone();
                let tx = self.saved_openings.tx.clone();
                let resume = if refresh.live_turn.is_some() {
                    ResumeModelSettings::RefreshLiveAfterRead
                } else {
                    ResumeModelSettings::PreserveAfterRead
                };
                let task = tokio::spawn(async move {
                    let result = view.resume_thread(&settings, config, child, resume).await;
                    tx.send(AppEvent::AgentSwitchPrepared {
                        request,
                        result: Box::new(WarmResult::Refreshed {
                            result,
                            metadata: view.take_attachment_metadata(child),
                        }),
                    });
                });
                let read = self
                    .saved_openings
                    .agent
                    .as_mut()
                    .and_then(|s| s.warm.as_mut())
                    .expect("validated warm switch");
                read.refresh = Some(refresh);
                read._task = AbortOnDropHandle::new(task);
                return Ok(());
            }
            WarmResult::Metadata(result) => result,
            WarmResult::Refreshed { result, metadata } => {
                let Some(mut pending) = self.take_agent_switch() else {
                    return Ok(());
                };
                if approval && result.is_err() {
                    return Ok(());
                }
                let ready = if stale || self.should_attach_live_thread_for_selection(child) {
                    // A concurrent writer makes the snapshot boundary ambiguous. Use
                    // the serialized path once rather than racing the stream in a loop.
                    Ready::Select
                } else {
                    let refresh = pending
                        .warm
                        .take()
                        .and_then(|read| read.refresh)
                        .expect("pending refresh");
                    self.install_warm_refresh(server, child, refresh, result, metadata)
                        .await
                };
                pending
                    .destination
                    .select(self, tui, server, child, ready)
                    .await?;
                self.apply_switch_input(child, pending);
                return Ok(());
            }
        };
        let Some(pending) = self.take_agent_switch() else {
            return Ok(());
        };
        let settings = if result.is_ok() {
            ResumeModelSettings::PreserveAfterRead
        } else {
            ResumeModelSettings::PreserveExistingThread
        };
        let thread = result.map(|response| {
            server.remember_read_state(child, response.read_state);
            response.thread
        });
        // A close notification can lag the read. Update picker liveness, but
        // don't reattach a closed worker to answer an old request.
        let loaded = thread.as_ref().is_ok_and(|thread| {
            matches!(
                thread.status,
                ThreadStatus::Active { .. } | ThreadStatus::Idle
            )
        });
        if self.apply_agent_liveness(child, thread) && (!approval || loaded) {
            pending
                .destination
                .select(self, tui, server, child, Ready::AfterRead(settings))
                .await?;
            self.apply_switch_input(child, pending);
        }
        Ok(())
    }

    async fn install_warm_refresh(
        &mut self,
        server: &mut AppServerSession,
        child: ThreadId,
        refresh: Refresh,
        result: Result<AppServerStartedThread>,
        metadata: crate::app_server_session::AttachmentMetadata,
    ) -> Ready {
        let prepared = |source| {
            Ready::Prepared(Selection {
                mode: SelectionMode::Live,
                source,
            })
        };
        let mut started = match result {
            Ok(started) => started,
            Err(err) => {
                tracing::warn!(%child, error = %err, "failed to refresh thread session before replay");
                return prepared(SelectionSource::RefreshFailed);
            }
        };
        // The separate settings notification can be newer than the resume response.
        // Keep the session and the replayed widget in agreement, including collaboration mode.
        if let Some(update) = refresh.settings.as_ref()
            && let Ok(cwd) = crate::app_server_session::decode_thread_cwd(
                &update.thread_settings.cwd,
                server.path_convention(),
            )
        {
            crate::app::thread_settings::apply_thread_settings_to_session(
                &mut started.session,
                &update.thread_settings,
                &cwd,
            );
        }
        if let Some(name) = refresh.name {
            started.session.thread_name = name;
        }
        let store = Arc::clone(&self.threads.thread_event_channels[&child].store);
        let mut history = store.lock().await;
        if let Some(turn) = refresh.live_turn {
            if self.threads.thread_event_channels[&child].history_may_be_incomplete
                || history.active_turn_id() != Some(&turn)
                || history.buffer_truncated
                || !started.turns.iter().any(|t| {
                    t.id == turn && t.status == codex_app_server_protocol::TurnStatus::InProgress
                })
            {
                return Ready::Select;
            }
            if started.blocks_direct_input {
                self.threads.agent_navigation.mark_parent_owned(child);
            }
            // Older settings or names must not override the confirmed session during replay.
            history.buffer.retain(|event| {
                !matches!(event, ThreadBufferedEvent::Notification(n)
                    if matches!(n.as_ref(), ServerNotification::ThreadSettingsUpdated(_)
                        | ServerNotification::ThreadNameUpdated(_)))
            });
            history.session = Some(started.session);
            return prepared(SelectionSource::Refreshed);
        }
        server.install_attachment_metadata(child, metadata, /*observed_receipt*/ false);
        self.apply_refreshed_snapshot_thread(child, started, &mut history);
        if let Some(snapshot) = refresh.goal {
            history.push_buffered_event(ThreadBufferedEvent::Notification(snapshot));
        }
        if let Some(update) = refresh.settings {
            history.push_buffered_event(ThreadBufferedEvent::Notification(Box::new(
                ServerNotification::ThreadSettingsUpdated(*update),
            )));
        }
        prepared(SelectionSource::Refreshed)
    }

    async fn warm_refresh(
        &self,
        child: ThreadId,
        destination: Destination,
        status: &ThreadStatus,
    ) -> Option<Refresh> {
        let channel = &self.threads.thread_event_channels[&child];
        let mut history = channel.store.lock().await;
        if !self.should_refresh_snapshot_session(child, /*is_replay_only*/ false, &history) {
            return None;
        }
        let approval = matches!(destination, Destination::Approval(_));
        if !approval && (history.inferred_session || history.session.is_none()) {
            return None;
        }
        let live_turn = match status {
            ThreadStatus::Idle if approval || history.active_turn_id().is_none() => None,
            ThreadStatus::Active { .. } if approval => None,
            ThreadStatus::Active { .. }
                if !history.buffer_truncated && !channel.history_may_be_incomplete =>
            {
                history.track_live_starts();
                Some(history.active_turn_id()?.to_owned())
            }
            ThreadStatus::Active { .. }
            | ThreadStatus::Idle
            | ThreadStatus::NotLoaded
            | ThreadStatus::SystemError => return None,
        };
        Some(Refresh {
            live_turn,
            ..Refresh::default()
        })
    }
}
