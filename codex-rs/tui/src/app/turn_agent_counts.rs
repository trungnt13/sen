//! Counts distinct subagents observed running during live turns.
//! Completed counts stay client-local so switching views cannot change a finished footer.

use super::App;
use super::app_server_event_targets::ServerNotificationThreadTarget;
use super::app_server_event_targets::server_notification_thread_target;
use crate::multi_agents::sub_agent_activity_display;
use codex_app_server_protocol::ServerNotification;
use codex_app_server_protocol::SessionSource;
use codex_app_server_protocol::ThreadItem;
use codex_app_server_protocol::ThreadItemPayload;
use codex_app_server_protocol::ThreadStatus;
use codex_app_server_protocol::Turn;
use codex_protocol::ThreadId;
use codex_protocol::protocol::SubAgentSource;
use std::collections::HashMap;
use std::collections::HashSet;
use uuid::Uuid;

#[derive(Default)]
pub(super) struct TurnAgentCounts {
    active: HashMap<ThreadId, ActiveTurnAgents>,
    completed: HashMap<(ThreadId, String), usize>,
    native: HashMap<(ThreadId, String), HashSet<(ThreadId, String, String)>>,
    // V2 spawn activity can arrive without a child thread metadata notification.
    parents: HashMap<ThreadId, ThreadId>,
    // The refresh ID protects live activity received while a metadata read is in flight.
    pub(super) running: HashMap<ThreadId, (bool, Option<Uuid>)>,
}

struct ActiveTurnAgents {
    turn_id: String,
    agents: HashSet<ThreadId>,
}

impl TurnAgentCounts {
    pub(super) fn count(&self, thread_id: ThreadId, turn_id: &str) -> Option<usize> {
        let key = (thread_id, turn_id.to_owned());
        let asm = self.completed.get(&key).copied();
        let native = self.native.get(&key).map(HashSet::len);
        (asm.is_some() || native.is_some()).then(|| asm.unwrap_or(0) + native.unwrap_or(0))
    }

    fn record_native_item(
        &mut self,
        thread_id: ThreadId,
        turn_id: &str,
        item: &ThreadItem,
        live: bool,
    ) {
        if let ThreadItemPayload::McpToolCall {
            server,
            tool,
            arguments,
            ..
        } = &item.payload
            && let Some(task_id) = match server.split('/').next() {
                Some("claude-code")
                    if matches!(
                        tool.as_str(),
                        "__agent_started" | "__agent_progress" | "__agent_completed"
                    ) =>
                {
                    arguments.get("task_id")
                }
                // Cursor child lifecycle cells carry the native agent ID, which stays stable
                // across the child's resumed runs; the child session ID does not.
                Some("cursor-agent") if tool.starts_with("Subagent ") => {
                    arguments.pointer("/cursor/agentId")
                }
                _ => None,
            }
            .and_then(serde_json::Value::as_str)
            && !task_id.is_empty()
        {
            self.native
                .entry((thread_id, turn_id.to_owned()))
                .or_default()
                .insert((thread_id, server.clone(), task_id.to_owned()));
            if !live
                || !self
                    .active
                    .get(&thread_id)
                    .is_some_and(|turn| turn.turn_id == turn_id)
            {
                return;
            }
            let mut ancestor = thread_id;
            for _ in 0..self.parents.len() {
                let Some(parent_id) = self.parents.get(&ancestor).copied() else {
                    break;
                };
                if parent_id == thread_id {
                    break;
                }
                if let Some(turn) = self.active.get(&parent_id) {
                    self.native
                        .entry((parent_id, turn.turn_id.clone()))
                        .or_default()
                        .insert((thread_id, server.clone(), task_id.to_owned()));
                }
                ancestor = parent_id;
            }
        }
    }

    pub(super) fn record_native_turns(&mut self, thread_id: ThreadId, turns: &[Turn]) {
        for turn in turns {
            for item in &turn.items {
                self.record_native_item(thread_id, &turn.id, item, /*live*/ false);
            }
        }
    }

    fn record_active_agent(&mut self, agent_id: ThreadId) {
        let mut ancestor = agent_id;
        // Follow only subagent edges, bounding traversal in case ancestry contains a cycle.
        for _ in 0..self.parents.len() {
            let Some(parent_id) = self.parents.get(&ancestor) else {
                break;
            };
            if *parent_id == agent_id {
                break;
            }
            if let Some(turn) = self.active.get_mut(parent_id) {
                turn.agents.insert(agent_id);
            }
            ancestor = *parent_id;
        }
    }
}

impl App {
    pub(super) fn track_turn_agents(&mut self, notification: &ServerNotification) {
        let ServerNotificationThreadTarget::Thread(thread_id) =
            server_notification_thread_target(notification)
        else {
            return;
        };
        let refresh_id = self
            .agents_overview
            .active_refresh
            .map(|(request_id, _)| request_id);
        let state = &mut self.threads.turn_agent_counts;
        if let ServerNotification::ItemStarted(item) = notification {
            state.record_native_item(thread_id, &item.turn_id, &item.item, /*live*/ true);
        }
        if let ServerNotification::ItemCompleted(item) = notification {
            state.record_native_item(thread_id, &item.turn_id, &item.item, /*live*/ true);
        }
        let activity = match notification {
            ServerNotification::ItemStarted(item) => Some((&item.turn_id, &item.item)),
            ServerNotification::ItemCompleted(item) => Some((&item.turn_id, &item.item)),
            _ => None,
        }
        .and_then(|(turn_id, item)| {
            sub_agent_activity_display(&item.payload).map(|activity| (turn_id, activity))
        });
        if let Some((turn_id, activity)) = activity {
            let agent_id = activity.thread_id;
            if activity.is_running_hint {
                state.parents.insert(agent_id, thread_id);
                // A fast child may have finished before its parent's spawn item arrives.
                state.running.entry(agent_id).or_insert((true, refresh_id));
                if state
                    .active
                    .get(&thread_id)
                    .is_none_or(|turn| &turn.turn_id == turn_id)
                {
                    state.record_active_agent(agent_id);
                }
            } else if !state.active.contains_key(&agent_id) {
                // Do not stop a newer child turn because its earlier completion arrived late.
                state.running.insert(agent_id, (false, refresh_id));
            }
            self.sample_turn_agents();
            return;
        }
        match notification {
            ServerNotification::TurnStarted(started) => {
                if state
                    .completed
                    .contains_key(&(thread_id, started.turn.id.clone()))
                {
                    return;
                }
                state.running.insert(thread_id, (true, refresh_id));
                if state
                    .active
                    .get(&thread_id)
                    .is_none_or(|turn| turn.turn_id != started.turn.id)
                {
                    state.active.insert(
                        thread_id,
                        ActiveTurnAgents {
                            turn_id: started.turn.id.clone(),
                            agents: HashSet::new(),
                        },
                    );
                }
            }
            ServerNotification::TurnCompleted(completed) => {
                if state
                    .active
                    .get(&thread_id)
                    .is_some_and(|turn| turn.turn_id != completed.turn.id)
                {
                    return;
                }
                state.running.insert(thread_id, (false, refresh_id));
            }
            ServerNotification::ThreadStatusChanged(status) => {
                state.running.insert(
                    thread_id,
                    (
                        matches!(status.status, ThreadStatus::Active { .. }),
                        refresh_id,
                    ),
                );
            }
            ServerNotification::ThreadClosed(_)
            | ServerNotification::ThreadArchived(_)
            | ServerNotification::ThreadDeleted(_) => {
                state.running.insert(thread_id, (false, refresh_id));
                state.active.remove(&thread_id);
            }
            ServerNotification::ThreadStarted(_) => {}
            _ => return,
        }

        self.sample_turn_agents();

        let state = &mut self.threads.turn_agent_counts;
        if let ServerNotification::TurnCompleted(completed) = notification
            && let Some(turn) = state.active.remove(&thread_id)
        {
            state
                .completed
                .insert((thread_id, completed.turn.id.clone()), turn.agents.len());
        }
    }

    pub(super) fn sample_turn_agents(&mut self) {
        let state = &mut self.threads.turn_agent_counts;
        let threads = &self.threads.overview.threads;
        for (agent_id, thread) in threads {
            if let Some(thread) = thread
                && let SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
                    parent_thread_id, ..
                }) = &thread.source
            {
                state.parents.insert(*agent_id, *parent_thread_id);
            }
        }
        let running_agents: Vec<_> = state
            .parents
            .keys()
            .copied()
            .filter(|agent_id| {
                state.running.get(agent_id).map_or_else(
                    || {
                        threads
                            .get(agent_id)
                            .and_then(Option::as_ref)
                            .is_some_and(|thread| {
                                matches!(thread.status, ThreadStatus::Active { .. })
                            })
                    },
                    |(running, _)| *running,
                )
            })
            .collect();
        for agent_id in running_agents {
            state.record_active_agent(agent_id);
        }
        self.sync_active_agents();
    }

    pub(super) fn sync_active_agents(&mut self) {
        let items = &self.chat_widget.local_settings.tui.status_line;
        if !items.iter().flatten().any(|id| id == "active-agents") {
            return;
        }
        let running = &self.threads.turn_agent_counts.running;
        let (mut active, mut total, mut sides) = (0, 0, 0);
        for (id, entry) in &self.threads.agent_navigation.threads {
            let busy = running.get(id).map_or(entry.is_running, |(busy, _)| *busy);
            if let Some(side) = self.threads.side_threads.get(id) {
                sides += usize::from(busy && Some(side.parent_thread_id) == self.primary_thread_id);
            } else if Some(*id) != self.primary_thread_id
                && (entry.agent_path.is_some() || self.is_sidebar_agent(*id))
            {
                total += 1;
                active += usize::from(busy);
            }
        }
        self.chat_widget.set_active_agents((active, total, sides));
    }
}
