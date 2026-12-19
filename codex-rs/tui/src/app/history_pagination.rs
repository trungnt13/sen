//! Load bounded history pages into the transcript before updating its owned or inline viewport.

use std::collections::HashSet;
use std::ops::Range;

use super::passive_pane::PassivePane;
use super::*;
use crate::app_server_session::HISTORY_ITEM_PAGE_LIMIT;
use crate::app_server_session::thread_items_page_params;
use crate::motion::MotionMode;
use crate::pager_overlay::TranscriptHistoryState;
use crate::thread_transcript::RawReasoningVisibility;
use crate::thread_transcript::TranscriptCells;
use crate::thread_transcript::thread_items_to_transcript_cells;
use codex_app_server_protocol::ClientRequest;
use codex_app_server_protocol::ThreadItemsListResponse;

#[path = "history_completion.rs"]
mod completion;
#[path = "history_page_view.rs"]
mod page_view;

const SCROLLBACK_REFILL_MAX_WAIT: Duration = Duration::from_secs(5);

impl App {
    /// Start one bounded page request shared by scrollback refill and the transcript overlay.
    pub(crate) fn request_older_history_page(
        &self,
        app_server: &mut AppServerSession,
        thread_id: ThreadId,
    ) -> bool {
        let Some(cursor) = app_server.begin_older_history_page(thread_id) else {
            return false;
        };
        tracing::debug!(
            %thread_id,
            %cursor,
            overlay = self.overlay.is_some(),
            "loading older transcript history page"
        );
        let request_id = app_server.next_request_id();
        let request_handle = app_server.request_handle();
        let app_event_tx = self.app_event_tx.clone();
        tokio::spawn(async move {
            let result = request_handle
                .request_typed::<ThreadItemsListResponse>(ClientRequest::ThreadItemsList {
                    request_id,
                    params: thread_items_page_params(
                        thread_id,
                        /*turn_id*/ None,
                        Some(cursor.clone()),
                        HISTORY_ITEM_PAGE_LIMIT,
                    ),
                })
                .await
                .map_err(|err| err.to_string());
            app_event_tx.send(AppEvent::OlderThreadHistoryLoaded {
                thread_id,
                cursor,
                result,
            });
        });
        true
    }

    pub(super) async fn handle_older_history_page(
        &mut self,
        tui: &mut tui::Tui,
        app_server: &mut AppServerSession,
        thread_id: ThreadId,
        cursor: &str,
        result: Result<ThreadItemsListResponse, String>,
    ) -> Result<()> {
        if !app_server.is_older_history_page_pending(thread_id, cursor) {
            return Ok(());
        }
        // The widget can already belong to the destination while the transcript still replays.
        let parked = self.current_displayed_thread_id() != Some(thread_id);
        if (!parked && self.awaiting_thread_switch_replay(tui))
            || self.history_page_target(thread_id).is_none()
            || (!parked && tui.is_owned_screen() && !self.scrollback_has_older_history)
        {
            app_server.cancel_older_history_page(thread_id, cursor);
            return Ok(());
        }
        let page = result.map_err(|err| color_eyre::eyre::eyre!(err))?;
        let Some(store) = self
            .threads
            .thread_event_channels
            .get(&thread_id)
            .map(|channel| Arc::clone(&channel.store))
        else {
            app_server.cancel_older_history_page(thread_id, cursor);
            return Ok(());
        };
        let (cwd, mut turns) = {
            let store = store.lock().await;
            (
                store
                    .session
                    .as_ref()
                    .map(|session| session.cwd.to_path_buf())
                    .unwrap_or_else(|| self.config.cwd.to_path_buf()),
                store.turns.clone(),
            )
        };
        let items = app_server
            .apply_older_history_page(thread_id, cursor, page, &mut turns)
            .await?;
        let hidden_item_ids = hidden_review_item_ids(&turns);
        let visibility = if self.config.show_raw_agent_reasoning {
            RawReasoningVisibility::Visible
        } else {
            RawReasoningVisibility::Hidden
        };
        let width = tui.terminal.last_known_screen_size.width;
        self.remove_hidden_review_cells(tui, &turns, &hidden_item_ids, thread_id, &cwd, visibility);
        let split_turn = items
            .last()
            .and_then(|(turn_id, last)| {
                turns.iter().find(|turn| {
                    turn.id == *turn_id
                        && matches!(turn.status, TurnStatus::Completed | TurnStatus::Interrupted)
                        && turn.items.last().is_some_and(|item| item.id() != last.id())
                })
            })
            .filter(|_| self.local_settings.transcript_mode.is_owned());
        let split_insertion = self
            .history_page_target(thread_id)
            .and_then(|(mut target, _)| split_image_insertion(target.transcript().1, split_turn));
        let (mut cells, split_images) = self.project_older_history_cells(
            items,
            &turns,
            &hidden_item_ids,
            thread_id,
            &cwd,
            visibility,
            split_insertion.is_some(),
        );
        for cell in &mut cells {
            if let Some(cell) = Arc::get_mut(cell) {
                self.prepare_collab_history(app_server, cell);
            }
        }
        let has_older = app_server.has_older_history(thread_id);
        let (inserted, close_overlay) = self
            .history_page_target(thread_id)
            .map(|(mut target, overlay)| {
                target.insert_older_page(
                    overlay,
                    cells,
                    split_images,
                    split_insertion,
                    &turns,
                    has_older,
                )
            })
            .unwrap_or_default();
        if close_overlay && !parked {
            self.close_transcript_overlay(tui);
        }
        merge_older_turns(&mut store.lock().await.turns, turns);

        if parked || tui.is_owned_screen() {
            self.finish_owned_history_page(tui, app_server, thread_id, inserted);
            return Ok(());
        }
        self.finish_inline_history_page(tui, app_server, thread_id, width, inserted);
        Ok(())
    }

    pub(super) fn fail_older_history_page(&mut self, tui: &tui::Tui, thread_id: ThreadId) {
        let Some((mut target, overlay)) = self.history_page_target(thread_id) else {
            return;
        };
        let (view, _) = target.transcript();
        view.cancel_beginning();
        view.history = TranscriptHistoryState::Failed;
        if let PassivePane::Resident(thread) = target
            && thread.transcript_reflow.refill_deadline.is_some()
        {
            thread.transcript_reflow.schedule_immediate();
        }
        if let Some(Overlay::Transcript(overlay)) = overlay {
            overlay.set_history_state(TranscriptHistoryState::Failed);
        }
        tui.frame_requester().schedule_frame();
    }

    /// Project each terminal row on the page containing the end of its turn.
    #[allow(
        clippy::too_many_arguments,
        reason = "Projection needs the thread context and whether its split turn has a rendered end."
    )]
    fn project_older_history_cells(
        &mut self,
        mut items: Vec<(String, ThreadItemPayload)>,
        turns: &[Turn],
        hidden_item_ids: &HashSet<(&str, &str)>,
        thread_id: ThreadId,
        cwd: &std::path::Path,
        visibility: RawReasoningVisibility,
        relocate_split_images: bool,
    ) -> (TranscriptCells, TranscriptCells) {
        self.threads
            .turn_agent_counts
            .record_native_turns(thread_id, turns);
        let mut unfinished = HashSet::new();
        if matches!(self.app_server_target, AppServerTarget::Cloud)
            && let Some((PassivePane::Resident(thread), _)) = self.history_page_target(thread_id)
            && thread.chat_widget.thread_id() == Some(thread_id)
        {
            // A live cell can outlast its notification. Keep the row in the store,
            // but don't prepend it again when paging across the recovery window.
            items.retain(|(turn, item)| {
                !thread.chat_widget.has_rendered_cloud_text(turn, item.id())
            });
            for (turn_id, item) in items.iter().rev().filter(|(turn, item)| {
                matches!(item, ThreadItemPayload::AgentMessage { .. })
                    && !hidden_item_ids.contains(&(turn.as_str(), item.id()))
            }) {
                if let Some(turn) = turns.iter().find(|turn| turn.id == *turn_id)
                    && let Some(entry) = turn.items.iter().find(|entry| entry.id() == item.id())
                    && let Some(key) =
                        thread
                            .chat_widget
                            .remember_older_cloud_reply(turn_id, entry, &turn.status)
                {
                    unfinished.insert(key);
                }
            }
        }
        let mut cells = TranscriptCells::new();
        let mut split_images = Vec::new();
        let show_communication = self.threads.agent_navigation.is_parent_owned(thread_id);
        let agent_role = self.chat_widget.collab_agent_metadata(thread_id).agent_role;
        let project = |items: &[(String, ThreadItemPayload)], config: &Config| {
            thread_items_to_transcript_cells(
                Some(thread_id),
                cwd,
                items.iter().map(|(_, item)| item.clone()),
                visibility,
                Some(config),
                show_communication,
                agent_role.as_deref(),
            )
        };
        for (range, turn_end) in completion::group_turn_items(&items, turns) {
            let start = cells.len();
            if let Some(turn) = turns.iter().find(|turn| {
                items[range.clone()]
                    .first()
                    .is_some_and(|(turn_id, _)| turn.id == *turn_id)
            }) {
                cells.push(Arc::new(history_cell::TurnActivityBoundary::Begin(
                    turn.id.clone(),
                )));
            }
            // Internal prompts stay invisible, but still separate adjacent tool groups.
            for visible in items[range]
                .split(|(turn_id, item)| hidden_item_ids.contains(&(turn_id.as_str(), item.id())))
            {
                for chunk in visible.split_inclusive(|(turn, item)| {
                    unfinished.contains(&(turn.clone(), item.id().to_owned()))
                }) {
                    let anchor = chunk.last().and_then(|(turn, item)| {
                        let key = (turn.clone(), item.id().to_owned());
                        unfinished.get(&key).cloned()
                    });
                    let split = chunk.len() - usize::from(anchor.is_some());
                    cells.extend(project(&chunk[..split], &self.config));
                    if let Some(key) = anchor {
                        let mut reply = project(&chunk[split..], &self.config);
                        if let Some(markdown) = reply.iter_mut().find_map(|cell| {
                            Arc::get_mut(cell)?
                                .as_any_mut()
                                .downcast_mut::<history_cell::AgentMarkdownCell>()
                        }) {
                            markdown.interrupted_item = Some(key);
                        }
                        cells.extend(reply);
                    }
                }
            }
            for end in start + 1..=cells.len() {
                history_cell::TurnActivityBoundary::position_header(&mut cells[start..end]);
            }
            let Some(turn) = turn_end else {
                if relocate_split_images {
                    split_images.extend(
                        cells.extract_if(start.., |cell| generated_image(cell.as_ref()).is_some()),
                    );
                }
                continue;
            };
            if self.local_settings.transcript_mode.is_owned()
                && turn.status != TurnStatus::InProgress
            {
                cells[start..].sort_by_key(|cell| generated_image(cell.as_ref()).is_some());
            }
            if turn.status == TurnStatus::Interrupted
                && !self.threads.side_threads.contains_key(&thread_id)
            {
                cells.push(Arc::new(history_cell::InterruptionNotice(Some(
                    turn.id.clone(),
                ))));
            }
            if self.local_settings.transcript_mode.is_owned()
                && matches!(turn.status, TurnStatus::Failed | TurnStatus::Interrupted)
            {
                cells.push(Arc::new(
                    history_cell::TurnActivityBoundary::UnsuccessfulEnd,
                ));
            }
            if turn.status == TurnStatus::Completed
                && let Some(mut completion) = self
                    .history_page_target(thread_id)
                    .and_then(|(mut target, _)| target.older_completion_cell(thread_id, turn))
            {
                completion
                    .set_agent_count(self.threads.turn_agent_counts.count(thread_id, &turn.id));
                cells.push(Arc::new(completion));
            }
        }
        for cell in cells
            .iter_mut()
            .chain(&mut split_images)
            .filter_map(Arc::get_mut)
        {
            self.link_viewed_image(cell);
        }
        (cells, split_images)
    }

    /// Continue explicit history traversal without rewriting native scrollback.
    fn finish_owned_history_page(
        &mut self,
        tui: &mut tui::Tui,
        app_server: &mut AppServerSession,
        thread_id: ThreadId,
        inserted: Range<usize>,
    ) {
        let focused = self.current_displayed_thread_id() == Some(thread_id);
        let browsing = focused && self.browsing_needs_history();
        let active = focused && self.overlay.is_none();
        let has_older = app_server.has_older_history(thread_id);
        let motion = MotionMode::from_animations_enabled(self.local_settings.tui.animations);
        let Some((mut target, _)) = self.history_page_target(thread_id) else {
            return;
        };
        let (view, cells, active_cell) = match &mut target {
            PassivePane::Resident(thread) => (
                &mut thread.transcript_view,
                &thread.transcript_cells,
                thread.chat_widget.active_activity_cell(),
            ),
            PassivePane::Captured(pane) => (&mut pane.view, &pane.cells, None),
        };
        // A page for a parked view must never overwrite the active user's clipboard.
        if !active && view.is_yanking_history() {
            view.cancel_beginning();
        }
        let continue_to_start = view.history == TranscriptHistoryState::LoadingBeginning;
        view.history = if has_older {
            TranscriptHistoryState::Partial
        } else {
            TranscriptHistoryState::Complete
        };
        view.reveal_older_page(cells, inserted, motion, active_cell);
        if continue_to_start && !has_older {
            let action = view.finish_jump_to_beginning(cells);
            if let Some((characters, result)) = view.copy_action(
                tui,
                cells,
                &action,
                crate::clipboard_copy::CopyFormat::Markdown,
            ) {
                view.show_copy_feedback(&result, characters);
            }
        }
        view.resume_copy_navigation(cells);
        // A wheel can reach the top of the other pane. Keep its explicit request
        // alive across empty pages without prefetching for background threads.
        let passive_wait = view.waiting_for_older_page()
            && self.overlay.is_none()
            && self
                .conversation_frame
                .side_pane()
                .is_some_and(|pane| pane.passive_thread == thread_id);
        if has_older
            && (continue_to_start
                || browsing
                || passive_wait
                || (focused && self.transcript_needs_history()))
            && self.request_older_history_page(app_server, thread_id)
            && let Some((mut target, _)) = self.history_page_target(thread_id)
        {
            target.transcript().0.history = if continue_to_start {
                TranscriptHistoryState::LoadingBeginning
            } else {
                TranscriptHistoryState::LoadingOlder
            };
        }
        tui.frame_requester().schedule_frame();
    }

    /// Update the overlay per page and batch native scrollback replays.
    fn finish_inline_history_page(
        &mut self,
        tui: &mut tui::Tui,
        app_server: &mut AppServerSession,
        thread_id: ThreadId,
        width: u16,
        inserted: Range<usize>,
    ) {
        let mut next_request = None;
        if let Some(Overlay::Transcript(overlay)) = self.overlay.as_mut() {
            next_request = overlay.finish_history_page(
                tui,
                inserted,
                MotionMode::from_animations_enabled(self.local_settings.tui.animations),
                if self.thread_views.current().scrollback_has_older_history {
                    TranscriptHistoryState::Partial
                } else {
                    TranscriptHistoryState::Complete
                },
            );
            // Finish a deferred refill if the overlay opened between pages.
            if self.transcript_reflow.refill_deadline.take().is_some() {
                self.schedule_immediate_resize_reflow(tui);
            }
        } else {
            let wrap_width = self.chat_widget.history_wrap_width(width);
            let rendered_rows = self
                .render_transcript_lines_for_reflow(wrap_width)
                .lines
                .len();
            if self.scrollback_history_needs_top_up(rendered_rows)
                && self.request_older_history_page(app_server, thread_id)
            {
                // Bound the wait from the first buffered page, even if later requests stall.
                if self.transcript_reflow.refill_deadline.is_none() {
                    self.transcript_reflow.refill_deadline =
                        Some(Instant::now() + SCROLLBACK_REFILL_MAX_WAIT);
                    tui.frame_requester()
                        .schedule_frame_in(SCROLLBACK_REFILL_MAX_WAIT);
                }
                return;
            }
            self.transcript_reflow.refill_deadline = None;
            self.schedule_immediate_resize_reflow(tui);
        }
        if let Some(request) = next_request
            && self.request_older_history_page(app_server, thread_id)
            && let Some(Overlay::Transcript(overlay)) = self.overlay.as_mut()
        {
            overlay.set_history_state(request);
        }
        tui.frame_requester().schedule_frame();
    }
}

fn generated_image(cell: &dyn HistoryCell) -> Option<&history_cell::ImageGenerationHistoryCell> {
    cell.as_any()
        .downcast_ref::<history_cell::ImageGenerationHistoryCell>()
        .filter(|image| image.is_turn_output())
}

/// The first page can contain the answer while an older page contains its image.
fn split_image_insertion(
    existing: &[Arc<dyn HistoryCell>],
    split_turn: Option<&Turn>,
) -> Option<usize> {
    let turn = split_turn?;
    let end = existing.iter().position(|cell| {
        let cell = cell.as_any();
        cell.downcast_ref::<history_cell::FinalMessageSeparator>()
            .is_some_and(|cell| cell.turn_id.as_deref() == Some(turn.id.as_str()))
            || cell
                .downcast_ref::<history_cell::InterruptionNotice>()
                .is_some_and(|cell| cell.0.as_deref() == Some(turn.id.as_str()))
    })?;
    Some(
        existing[..end]
            .iter()
            .rposition(|cell| generated_image(cell.as_ref()).is_none())
            .map_or(0, |index| index + 1),
    )
}

/// Classify internal review prompts across page boundaries before rendering any older items.
pub(super) fn hidden_review_item_ids(turns: &[Turn]) -> HashSet<(&str, &str)> {
    let mut hidden = HashSet::new();
    let mut review_mode = false;
    for (index, turn) in turns.iter().enumerate() {
        let hidden_nested_review_turn = index
            .checked_sub(/*rhs*/ 1)
            .and_then(|previous| turns.get(previous))
            .is_some_and(|previous| {
                crate::app_backtrack::is_hidden_nested_review_turn(previous, turn)
            });
        for item in &turn.items {
            match &item.payload {
                ThreadItemPayload::EnteredReviewMode { .. } => review_mode = true,
                ThreadItemPayload::ExitedReviewMode { .. } => review_mode = false,
                ThreadItemPayload::UserMessage { .. }
                    if review_mode || hidden_nested_review_turn =>
                {
                    hidden.insert((turn.id.as_str(), item.id()));
                }
                _ => {}
            }
        }
    }
    hidden
}

/// Preserve events received while the request was in flight and deduplicate overlapping pages.
pub(super) fn merge_older_turns(current_turns: &mut Vec<Turn>, mut older_turns: Vec<Turn>) {
    older_turns.retain_mut(|turn| {
        let Some(current) = current_turns
            .iter_mut()
            .find(|current| current.id == turn.id)
        else {
            return true;
        };
        let items = std::mem::take(&mut turn.items)
            .into_iter()
            .filter(|item| !current.items.iter().any(|known| known.id() == item.id()))
            .collect::<Vec<_>>();
        if current.items_view == codex_app_server_protocol::TurnItemsView::NotLoaded {
            current.items_view = turn.items_view;
        }
        current.items.splice(0..0, items);
        false
    });
    current_turns.splice(0..0, older_turns);
}

#[cfg(test)]
#[path = "history_pagination_tests.rs"]
mod tests;
