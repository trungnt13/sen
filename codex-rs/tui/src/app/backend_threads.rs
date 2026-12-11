//! Retained state for TUI conversations.
use super::agent_navigation::AgentPickerThreadVisibility;
use super::*;
use crate::backend_id::BackendId;
use crate::backend_id::ThreadKey;
use codex_app_server_client::AppServerEvent;
use std::collections::hash_map::Entry;

impl App {
    /// The native worker can see a turn start while the TUI awaits the destination.
    /// Keep the source store alongside that stream until its queued events arrive.
    pub(super) async fn unsubscribe_idle_thread(
        &mut self,
        session: &mut AppServerSession,
        thread_id: ThreadId,
    ) -> Result<bool> {
        if let AppServerRequestHandle::Cloud(handle) = session.request_handle() {
            if let Some(pending) = handle.unsubscribe_if_idle(thread_id.to_string()).await? {
                if self
                    .backend_registry
                    .observe(session.backend_id(), thread_id)
                {
                    if let Some(channel) = self.threads.thread_event_channels.get(&thread_id) {
                        let mut store = channel.store.lock().await;
                        store.pending_cloud_turn = Some(pending);
                        store.poll_cloud_turn();
                    }
                    self.threads
                        .overview
                        .dispatched_requests
                        .entry(thread_id)
                        .or_default();
                }
                return Ok(false);
            }
        } else {
            session.thread_unsubscribe(thread_id).await?;
        }
        Ok(true)
    }

    pub(super) async fn detach_idle_threads_for_navigation(
        &mut self,
        session: &mut AppServerSession,
        destination: ThreadId,
    ) {
        let owner = session.backend_id();
        let native = !matches!(session.request_handle(), AppServerRequestHandle::Cloud(_));
        let voice_owner = self.voice_owner_thread_id();
        for (id, channel) in &self.threads.thread_event_channels {
            if *id == destination
                || self.threads.side_threads.contains_key(id)
                || self.saved_openings.preparing(*id, Some(channel))
                || channel.backend_id.is_some_and(|backend| backend != owner)
            {
                continue;
            }
            let store = channel.store.lock().await;
            if store.active_turn_id().is_none() && store.pending_replay_requests().is_empty() {
                continue;
            }
            if !self.backend_registry.observe(owner, *id) {
                continue;
            }
            if let Entry::Vacant(entry) = self.threads.overview.dispatched_requests.entry(*id) {
                entry.insert(Vec::new());
                if native
                    && channel.attachment() == ThreadEventAttachment::Live
                    && voice_owner != Some(*id)
                    && !self.threads.overview.blank_sessions.contains_key(id)
                {
                    self.threads
                        .navigation_subscriptions
                        .insert(owner.thread(*id), store.active_turn_id().map(str::to_owned));
                }
            }
        }
        self.detach_current_thread_for_navigation(session, Some(destination))
            .await;
    }

    pub(super) async fn release_finished_navigation_subscription(
        &mut self,
        session: &AppServerSession,
        thread_id: ThreadId,
        notification: &ServerNotification,
    ) {
        let key = session.backend_id().thread(thread_id);
        let Some(active_turn) = self.threads.navigation_subscriptions.get_mut(&key) else {
            return;
        };
        match notification {
            ServerNotification::TurnStarted(started) => {
                *active_turn = Some(started.turn.id.clone());
                return;
            }
            ServerNotification::TurnCompleted(completed)
                if active_turn
                    .as_ref()
                    .is_none_or(|id| id == &completed.turn.id) =>
            {
                *active_turn = None;
            }
            ServerNotification::ServerRequestResolved(_) if active_turn.is_none() => {}
            _ => return,
        }
        if self.thread_backend_id(thread_id) != Some(key.backend_id)
            || self.current_displayed_thread_id() == Some(thread_id)
            || self.threads.thread_event_channels.contains_key(&thread_id)
            || self.threads.side_threads.contains_key(&thread_id)
            || self.voice_owner_thread_id() == Some(thread_id)
            || self
                .threads
                .overview
                .blank_sessions
                .contains_key(&thread_id)
            || self
                .threads
                .overview
                .pending_archives
                .contains_key(&thread_id)
            || self
                .threads
                .temporary_structured_requests
                .contains_key(&thread_id)
            || self
                .threads
                .overview
                .dispatched_requests
                .get(&thread_id)
                .is_some_and(|requests| !requests.is_empty())
            || self
                .threads
                .dynamic_tool_tasks
                .iter()
                .any(|((owner, _), task)| {
                    *owner == key.backend_id
                        && ThreadId::from_string(&task.source).is_ok_and(|id| id == thread_id)
                })
        {
            return;
        }
        if let Err(error) = session.request_view().thread_unsubscribe(thread_id).await {
            tracing::warn!(%thread_id, %error, "failed to unsubscribe finished background turn");
            return;
        }
        self.threads.navigation_subscriptions.remove(&key);
        self.threads.overview.dispatched_requests.remove(&thread_id);
        self.abort_thread_event_listener(thread_id);
    }
}

pub(super) struct ParkedSubscription {
    pub(super) store: Arc<Mutex<ThreadEventStore>>,
    /// Navigation is kept only while this task's replay store survives.
    pub(super) agents: Option<AgentNavigationState>,
}

#[derive(Default)]
pub(super) struct BackendThreads {
    pub(super) overview: agents_overview::OverviewThreads,
    pub(super) thread_event_channels: HashMap<ThreadId, ThreadEventChannel>,
    /// Stores of subscribed running turns whose root channels were reset by navigation.
    pub(super) parked_stores: HashMap<ThreadKey, ParkedSubscription>,
    // The active turn for each navigation-only marker, independent of bounded replay.
    pub(super) navigation_subscriptions: HashMap<ThreadKey, Option<String>>,
    pub(super) thread_event_listener_tasks: HashMap<ThreadId, JoinHandle<()>>,
    pub(super) agent_navigation: AgentNavigationState,
    /// In-flight remote selections; confirmed settings live in each task's server snapshot.
    pub(super) pending_server_profiles: HashMap<ThreadId, PermissionProfileSelection>,
    pub(super) rename_errors: HashMap<ThreadKey, String>,
    pub(super) renames:
        HashMap<ThreadKey, (super::RenameOrigin, crate::reactive::edits::Edits<String>)>,
    pub(super) side_threads: HashMap<ThreadId, SideThreadState>,
    pub(super) sidebars: HashMap<Option<ThreadId>, sidebar::SidebarPane>,
    /// A parked parent view survives child cleanup until its own replay finishes.
    pub(super) side_companions: HashMap<ThreadId, SideCompanion>,
    pub(super) abandoned_side_threads: HashSet<ThreadId>,
    pub(super) pending_realtime_speech_replay: HashMap<ThreadId, Vec<(String, ThreadItemPayload)>>,
    pub(super) pending_realtime_transcript_replay:
        HashMap<ThreadId, VecDeque<crate::chatwidget::RealtimeTranscriptRecord>>,
    pub(super) realtime_replay_order: VecDeque<ThreadId>,
    pub(super) background_voice_error: Option<(ThreadId, String)>,
    pub(super) temporary_structured_requests: HashMap<
        ThreadId,
        (
            crate::temporary_structured_request::TemporaryThreadKind,
            mpsc::UnboundedSender<ServerNotification>,
        ),
    >,
    pub(super) pending_thread_titles:
        HashMap<(ThreadId, ThreadTitleDestination), CancellationToken>,
    pub(super) automatic_thread_titles: HashMap<ThreadId, auto_rename::AutoRenameState>,
    pub(super) turn_agent_counts: turn_agent_counts::TurnAgentCounts,
    pub(super) pending_app_server_requests: PendingAppServerRequests,
    pub(super) dynamic_tool_tasks: HashMap<
        (
            crate::backend_id::BackendId,
            codex_app_server_protocol::RequestId,
        ),
        dynamic_tool_tasks::DynamicToolTask,
    >,
    pub(super) turn_tips: turn_tips::TurnTips,
}

impl BackendThreads {
    /// An outgoing Cloud probe can settle idle without another notification.
    pub(super) async fn prune_parked_stores(&mut self) {
        let mut idle = Vec::new();
        for (key, parked) in &self.parked_stores {
            if !parked.store.lock().await.has_parked_turn() {
                idle.push(*key);
            }
        }
        for key in idle {
            self.parked_stores.remove(&key);
        }
    }

    pub(super) fn forget_parked_stores(&mut self, owner: BackendId) {
        self.parked_stores.retain(|key, _| key.backend_id != owner);
        for (key, _) in self
            .navigation_subscriptions
            .extract_if(|key, _| key.backend_id == owner)
        {
            self.overview.dispatched_requests.remove(&key.thread_id);
        }
    }

    /// Feed the existing replay buffer even after the root has lost its UI receiver.
    /// History takes over on completion or when the stream is no longer continuous.
    pub(super) async fn observe_parked_event(&mut self, owner: BackendId, event: &AppServerEvent) {
        use super::app_server_event_targets::ServerNotificationThreadTarget;
        use super::app_server_event_targets::server_notification_thread_target;
        if self.parked_stores.is_empty() && !matches!(event, AppServerEvent::Disconnected { .. }) {
            return;
        }
        let notification = match event {
            AppServerEvent::ServerNotification(n) => n.as_ref(),
            AppServerEvent::CloudInventoryChanged(Some(n))
                if matches!(
                    n.as_ref(),
                    ServerNotification::ThreadArchived(_) | ServerNotification::ThreadDeleted(_)
                ) =>
            {
                n.as_ref()
            }
            AppServerEvent::Lagged { .. } => {
                self.parked_stores.retain(|key, _| key.backend_id != owner);
                return;
            }
            AppServerEvent::Disconnected { .. } => {
                self.forget_parked_stores(owner);
                return;
            }
            AppServerEvent::ThreadStreamDisconnected(error) => {
                if let Ok(id) = ThreadId::from_string(&error.thread_id) {
                    self.parked_stores.remove(&owner.thread(id));
                }
                return;
            }
            AppServerEvent::ThreadStreamReconnected(id) => {
                if let Ok(id) = ThreadId::from_string(id) {
                    self.parked_stores.remove(&owner.thread(id));
                }
                return;
            }
            AppServerEvent::CloudInventoryChanged(_) | AppServerEvent::ServerRequest(_) => return,
        };
        let ServerNotificationThreadTarget::Thread(id) =
            server_notification_thread_target(notification)
        else {
            return;
        };
        for (key, parked) in &mut self.parked_stores {
            if key.backend_id != owner {
                continue;
            }
            let Some(agents) = &mut parked.agents else {
                continue;
            };
            if let ServerNotification::ThreadStarted(started) = notification
                && let Some(parent) =
                    super::loaded_threads::thread_spawn_parent_thread_id(&started.thread.source)
                && (parent == key.thread_id || agents.get(&parent).is_some())
            {
                let thread = &started.thread;
                agents.upsert(
                    id,
                    thread.agent_nickname.clone(),
                    thread.agent_role.clone(),
                    /*is_closed*/ false,
                );
                agents.set_agent_path(
                    id,
                    crate::app_server_session::source_agent_path(&thread.source),
                );
                agents.set_model_settings(
                    id,
                    thread.model.clone(),
                    thread.reasoning_effort.clone(),
                );
                if crate::app_server_session::thread_blocks_direct_input(thread) {
                    agents.mark_parent_owned(id);
                }
                agents.set_running(
                    id,
                    matches!(
                        thread.status,
                        codex_app_server_protocol::ThreadStatus::Active { .. }
                    ),
                );
            }
            if key.thread_id != id && agents.get(&id).is_none() {
                continue;
            }
            match notification {
                ServerNotification::TurnStarted(_) => agents.mark_running(id),
                ServerNotification::TurnCompleted(_) => agents.mark_stopped(id),
                ServerNotification::ThreadClosed(_) => agents.mark_closed(id),
                ServerNotification::ThreadArchived(_) => {
                    agents.mark_stopped(id);
                    agents.set_picker_thread_visibility(id, AgentPickerThreadVisibility::Hidden);
                }
                ServerNotification::ThreadUnarchived(_) => {
                    agents.set_picker_thread_visibility(id, AgentPickerThreadVisibility::Visible);
                }
                ServerNotification::ThreadDeleted(_) => agents.remove(id),
                _ => {
                    if let Some(activity) =
                        sub_agent_activity_item(notification).and_then(sub_agent_activity_display)
                    {
                        agents.record_sub_agent_activity(activity);
                    }
                }
            }
        }
        let key = owner.thread(id);
        let Some(parked) = self.parked_stores.get(&key) else {
            return;
        };
        let mut store = parked.store.lock().await;
        store.poll_cloud_turn();
        let ended = matches!(
            notification,
            ServerNotification::ThreadArchived(_)
                | ServerNotification::ThreadClosed(_)
                | ServerNotification::ThreadDeleted(_)
        ) || matches!(notification, ServerNotification::TurnStarted(n)
                if store.active_turn_id() != Some(n.turn.id.as_str()));
        store.push_notification_ref(notification);
        if ended || store.buffer_truncated || !store.has_parked_turn() {
            drop(store);
            self.parked_stores.remove(&key);
        }
    }
}
