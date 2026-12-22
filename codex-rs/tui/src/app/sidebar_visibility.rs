//! Restore the sidebar after hiding it or closing a tab opened through a link.

use super::agent_switch::Destination;
use super::agent_switch::Ready;
use super::sidebar::PaneFocus;
use super::sidebar::SidebarContent;
use super::sidebar::{self};
use super::*;
use crate::sidebar_tab_strip::SidebarTab;

pub(super) enum AgentOpening {
    Manual(Ready),
    Link(Ready),
}

pub(super) enum Link {
    Document(uuid::Uuid),
    Agent(ThreadId, Ready),
}

/// A closed sidebar has no focus. It may still have a hidden tab to restore.
/// Agent links share one tab, so retain the reader's identity across replacements.
pub(super) struct LinkOrigin {
    content: Option<SidebarContent>,
    focus: Option<PaneFocus>,
    zoomed_thread: Option<ThreadId>,
    pub(super) agent: Option<ThreadId>,
    pub(super) reader: Option<Box<super::SideCompanion>>,
}

impl LinkOrigin {
    // Closing from Main must not move focus into the restored reader.
    fn return_focus(&self, closing: PaneFocus) -> Option<PaneFocus> {
        self.focus.map(|focus| match focus {
            PaneFocus::Main => PaneFocus::Main,
            PaneFocus::Sidebar => closing,
        })
    }
}

impl sidebar::SidebarPane {
    /// Discard skipped tabs only once the selected reader is restored or
    /// confirmed unavailable. Until then even a closed tab marks a linked
    /// return (rather than Escape to the agent chooser).
    pub(super) fn pop_reader_origin(&mut self, agent: ThreadId) -> Option<LinkOrigin> {
        let index = self
            .link_history
            .iter()
            .rposition(|origin| origin.agent == Some(agent))?;
        self.link_history.truncate(index + 1);
        self.link_history.pop()
    }
}

impl App {
    /// A delayed switch may only replace the surface that requested it.
    pub(super) fn reader_tab_target(&self) -> Option<(ThreadId, Destination)> {
        let pane = self.sidebar()?;
        let agent = pane.agents.detail?;
        let destination = if pane.hidden_content() == Some(SidebarContent::Subagents) {
            Destination::RestoreReader
        } else {
            Destination::Tab(pane.visible_content()?)
        };
        let current = self.current_displayed_thread_id();
        if current == self.primary_thread_id
            || matches!(destination, Destination::Tab(SidebarContent::Chat(side))
                if current == Some(side) && self.active_side_parent_thread_id() == self.primary_thread_id)
        {
            Some((agent, destination))
        } else {
            None
        }
    }

    pub(super) fn focused_pane(&self) -> PaneFocus {
        if self.sidebar_has_focus() {
            PaneFocus::Sidebar
        } else {
            PaneFocus::Main
        }
    }

    pub(super) fn has_sidebar_link_history(&self) -> bool {
        self.sidebar()
            .is_some_and(|pane| !pane.link_history.is_empty())
    }

    pub(super) async fn follow_sidebar_link(
        &mut self,
        tui: &mut tui::Tui,
        server: &mut AppServerSession,
        link: Link,
    ) -> Result<()> {
        let parent = self.sidebar_parent();
        let pane = self.sidebar();
        let visible = pane.and_then(sidebar::SidebarPane::visible_content);
        let content = visible.or_else(|| pane?.hidden_content());
        let agent = pane.and_then(|pane| pane.agents.detail);
        let linked_agent = match link {
            Link::Document(_) => None,
            Link::Agent(id, _) => Some(id),
        };
        let origin = LinkOrigin {
            content,
            focus: visible.map(|_| self.focused_pane()),
            zoomed_thread: self.zoomed_thread,
            agent: agent.filter(|id| {
                content == Some(SidebarContent::Subagents) && linked_agent != Some(*id)
            }),
            reader: None,
        };
        // A manual switch clears history. Only carry the path across a successful link.
        let mut history = std::mem::take(&mut self.sidebar_mut().link_history);
        history.push(origin);
        let (destination, result) = match link {
            Link::Document(id) => (
                SidebarContent::Document(id),
                self.activate_sidebar_tab(tui, server, SidebarTab::Document(id))
                    .await,
            ),
            Link::Agent(id, ready) => {
                self.sidebar_mut().link_history = std::mem::take(&mut history);
                let result = self
                    .open_sidebar_agent(tui, server, id, AgentOpening::Link(ready))
                    .await;
                if let Some(pane) = self.threads.sidebars.get_mut(&parent) {
                    history = std::mem::take(&mut pane.link_history);
                }
                (SidebarContent::Subagents, result)
            }
        };
        if let Some(pane) = self.threads.sidebars.get_mut(&parent) {
            if result.is_ok()
                && pane.visible_content() == Some(destination)
                && (visible != Some(destination) || pane.agents.detail != agent)
            {
                // Following A → B → A must not leave a second return point for A.
                history.retain(|entry| {
                    if let Some(agent) = entry.agent {
                        return linked_agent != Some(agent);
                    }
                    entry.focus.is_none()
                        || entry.content.is_some_and(|content| {
                            content != destination && pane.has_content(content)
                        })
                });
            } else {
                history.pop();
            }
            pane.link_history = history;
        }
        result
    }

    /// Prepare a reader before closing its replacement. A root switch can
    /// evict a passive transcript without removing its sidebar return point.
    pub(super) fn previous_reader(&self, closing: SidebarTab) -> Option<ThreadId> {
        let root = self.primary_thread_id?;
        let pane = self.sidebar()?;
        if self.sidebar_parent() != Some(root)
            || pane.visible_content()?.tab() != Some(closing)
            || matches!(closing, SidebarTab::Chat(_))
        {
            return None;
        }
        // Match return_from_sidebar_link: skip tabs closed in the background,
        // but stop at a hidden origin even when its tab no longer exists.
        let origin = pane.link_history.iter().rev().find(|origin| {
            origin.agent.is_some()
                || origin.focus.is_none()
                || origin
                    .content
                    .is_some_and(|content| pane.has_content(content))
        })?;
        let agent = origin.agent?;
        if origin.return_focus(self.focused_pane())? == PaneFocus::Main
            && (origin.reader.is_some() || self.threads.side_companions.contains_key(&agent))
        {
            return None;
        }
        (self.current_displayed_thread_id() != Some(agent)
            && self.is_confirmed_sidebar_agent(root, agent)
            && !self.threads.overview.blocks_open(&agent)
            && !self
                .threads
                .parked_stores
                .contains_key(&self.thread_view_key(agent)))
        .then_some(agent)
    }

    pub(super) async fn restore_previous_reader(
        &mut self,
        tui: &mut tui::Tui,
        server: &mut AppServerSession,
        closing: SidebarTab,
        agent: ThreadId,
        ready: Ready,
    ) -> Result<()> {
        let closing_focus = self.focused_pane();
        // Link opening preserves the stack and rolls the visible tab back
        // on failure. Only consume the origin after selection succeeds.
        self.open_sidebar_agent(tui, server, agent, AgentOpening::Link(ready))
            .await?;
        if self.current_displayed_thread_id() != Some(agent) {
            return Ok(());
        }
        self.chat_widget.protect_reader_handoff();
        let pane = self.sidebar_mut();
        if let SidebarTab::Document(id) = closing {
            pane.remove_document(id);
        }
        if let Some(origin) = pane.pop_reader_origin(agent) {
            let focus = origin.return_focus(closing_focus);
            // SideReplayFinished restores this reader after queued history.
            if let Some(reader) = origin.reader {
                self.threads.side_companions.insert(agent, *reader);
            }
            self.zoomed_thread = origin.zoomed_thread.filter(|_| origin.focus == focus);
            if focus == Some(PaneFocus::Main)
                && let Some(parent) = self.primary_thread_id
            {
                self.app_event_tx
                    .send(AppEvent::FocusParentAfterAgentReplay { parent, agent });
                return Ok(());
            }
        }
        self.surface_pending_inactive_thread_interactive_requests()
            .await
    }

    pub(super) async fn return_from_sidebar_link(
        &mut self,
        tui: &mut tui::Tui,
        server: &mut AppServerSession,
        closing_focus: PaneFocus,
    ) -> Result<bool> {
        while let Some(origin) = self.sidebar_mut().link_history.pop() {
            let parent = self.sidebar_parent();
            let focus = origin.return_focus(closing_focus);
            if let Some(agent) = origin.agent {
                if !parent.is_some_and(|root| self.is_confirmed_sidebar_agent(root, agent)) {
                    continue;
                }
                if let Some(reader) = origin.reader {
                    self.threads.side_companions.insert(agent, *reader);
                }
                let pane = self.sidebar_mut();
                pane.agents.detail = Some(agent);
                pane.restore_content(SidebarContent::Subagents, PaneFocus::Main);
            }
            let pane = self.sidebar_mut();
            let content = origin.content.filter(|content| pane.has_content(*content));
            let Some(focus) = focus else {
                pane.dismiss(content);
                self.zoomed_thread = None;
                return Ok(true);
            };
            // Skip tabs closed in the background. A click from the composer keeps focus there.
            let Some(content) = content else { continue };
            pane.restore_content(content, focus);
            self.refresh_visible_folder(server);
            if content == SidebarContent::Chooser
                && let Some(parent) = parent
            {
                self.refresh_sidebar_files(server, parent).await;
            }
            if let (Some(parent), Some(agent)) = (parent, origin.agent)
                && (focus == PaneFocus::Sidebar
                    || !self.threads.side_companions.contains_key(&agent))
            {
                self.open_sidebar_agent(tui, server, agent, AgentOpening::Link(Ready::Select))
                    .await?;
                if self.current_displayed_thread_id() != Some(agent) {
                    continue;
                }
                if focus == PaneFocus::Main {
                    self.app_event_tx
                        .send(AppEvent::FocusParentAfterAgentReplay { parent, agent });
                }
            } else if let SidebarContent::Chat(id) = content
                && focus == PaneFocus::Sidebar
            {
                self.activate_sidebar_tab(tui, server, SidebarTab::Chat(id))
                    .await?;
            }
            self.zoomed_thread = origin.zoomed_thread.filter(|_| origin.focus == Some(focus));
            return Ok(true);
        }
        Ok(false)
    }

    pub(super) fn sidebar_is_hidden(&self) -> bool {
        self.sidebar()
            .and_then(sidebar::SidebarPane::hidden_content)
            .is_some()
    }

    /// Hide the sidebar while returning input to its parent conversation.
    pub(super) async fn hide_sidebar(
        &mut self,
        tui: &mut tui::Tui,
        app_server: &mut AppServerSession,
    ) -> Result<()> {
        if let Some(pair) = self.displayed_docked_agent() {
            return self
                .return_reader_focus(tui, app_server, pair, side_focus::ReaderFocus::Hide)
                .await;
        }
        if self.panel_focus().is_none() && self.sidebar_has_focus() {
            let previous = self.current_displayed_thread_id();
            let result = self.hide_focused_side_pane(tui, app_server).await;
            if self.current_displayed_thread_id() != previous {
                self.zoomed_thread = None;
            }
            return result;
        }
        if self.sidebar().is_some_and(sidebar::SidebarPane::can_hide) {
            self.zoomed_thread = None;
            if self.panel_focus() == Some(PaneFocus::Sidebar) {
                self.focus_current_parent_view(tui);
            }
            self.sidebar_mut().hide();
            tui.frame_requester().schedule_frame();
        }
        Ok(())
    }

    pub(super) async fn restore_sidebar(
        &mut self,
        tui: &mut tui::Tui,
        server: &mut AppServerSession,
    ) -> Result<()> {
        let content = self
            .sidebar()
            .and_then(|pane| pane.hidden_content().or_else(|| pane.visible_content()));
        let tab = content.and_then(SidebarContent::tab);
        if let Some(tab) = tab.filter(|tab| {
            self.sidebar()
                .is_some_and(|pane| pane.chat_tabs().ids.contains(tab))
        }) {
            if tab == SidebarTab::Subagents
                && self
                    .sidebar()
                    .is_some_and(|pane| pane.agents.detail.is_none())
            {
                self.sidebar_mut()
                    .show(SidebarContent::Subagents, PaneFocus::Sidebar);
                tui.frame_requester().schedule_frame();
                return Ok(());
            }
            self.activate_sidebar_tab(tui, server, tab).await?;
            if self.sidebar_has_focus() {
                self.zoomed_thread = None;
                tui.frame_requester().schedule_frame();
            }
            return Ok(());
        }
        self.open_sidebar_tabs(tui, server).await
    }
}
