//! Dispatch widget key actions in order and apply clipboard completions to their selection owner.

use super::*;
use crate::bottom_pane::ClipboardPasteTarget;
use crate::chatwidget::ClipboardTextFallback;
use crate::chatwidget::KeyEventAction;
use crate::clipboard_copy::CopyFormat;
use crate::clipboard_copy::worker::PasteSource;
use crate::clipboard_paste::PasteImageError;
use crate::keymap::KeymapContext;

impl App {
    pub(super) fn handle_widget_key_action(&mut self, tui: &mut tui::Tui, action: KeyEventAction) {
        match action {
            KeyEventAction::None => {}
            KeyEventAction::CopyLastResponse(text) => {
                let result = tui
                    .clipboard
                    .copy(text, CopyFormat::Markdown, tui.frame_requester());
                self.chat_widget.show_copy_result("last message", result);
            }
            KeyEventAction::PasteImage {
                text_fallback,
                context,
            } => {
                let implicit = context == ClipboardPasteContext::EmptyPaste;
                if implicit
                    && (!self
                        .key_chord_contexts(tui)
                        .contains(KeymapContext::Composer)
                        || self.reconnect.offline
                        || self.overlay.is_some()
                        || !tui.is_terminal_focused()
                        || !crate::terminal_capabilities::direct_clipboard_session())
                {
                    return;
                }
                let fallback = if let Some(key) = text_fallback {
                    let Some(target) =
                        self.right_click_paste_target(tui, PasteSource::Clipboard, Some(key))
                    else {
                        return;
                    };
                    Some(ClipboardTextFallback { key, target })
                } else {
                    None
                };
                // Do not read while the clipboard worker owns a copy or text paste.
                if tui.clipboard.is_busy() || self.pending_right_click_paste.is_some() {
                    if implicit {
                        return;
                    }
                    self.chat_widget
                        .add_info_message("Clipboard busy; try again".into(), /*hint*/ None);
                    return;
                }
                if matches!(
                    fallback.as_ref().map(|fallback| &fallback.target.1),
                    Some(
                        ClipboardPasteTarget::HistorySearch(_)
                            | ClipboardPasteTarget::VimSearch(..)
                    )
                ) {
                    self.start_clipboard_text_paste(
                        tui,
                        PasteSource::Clipboard,
                        text_fallback,
                        /*image_error*/ None,
                    );
                    return;
                }
                if implicit || cfg!(target_os = "linux") {
                    self.chat_widget
                        .start_image_paste(context, fallback, |frames| {
                            tui.clipboard.images.start(frames)
                        });
                } else {
                    #[cfg(not(target_os = "linux"))]
                    match self.chat_widget.paste_image(context, text_fallback) {
                        Ok(()) => {}
                        Err(err) if text_fallback.is_some() && err.allows_text_fallback() => {
                            let image_error = matches!(err, PasteImageError::ImageReadFailed(_))
                                .then(|| format!("Failed to paste image: {err}"));
                            self.start_clipboard_text_paste(
                                tui,
                                PasteSource::Clipboard,
                                text_fallback,
                                image_error,
                            );
                        }
                        Err(err) => {
                            tracing::warn!("failed to paste image: {err}");
                            self.chat_widget
                                .add_error_message(format!("Failed to paste image: {err}"));
                        }
                    }
                }
            }
        }
    }

    pub(super) fn finish_clipboard_image(&mut self, tui: &mut tui::Tui, event: &TuiEvent) {
        if let Some((fallback, error)) = self
            .thread_views
            .current_mut()
            .chat_widget
            .finish_image_paste(event, self.overlay.is_none())
            && self
                .right_click_paste_target(tui, PasteSource::Clipboard, Some(fallback.key))
                .as_ref()
                == Some(&fallback.target)
        {
            let image_error = matches!(error, PasteImageError::ImageReadFailed(_))
                .then(|| format!("Failed to paste image: {error}"));
            self.start_clipboard_text_paste(
                tui,
                PasteSource::Clipboard,
                Some(fallback.key),
                image_error,
            );
        }
    }

    pub(super) fn finish_clipboard(&mut self, tui: &mut tui::Tui, event: &TuiEvent) {
        self.finish_clipboard_image(tui, event);
        let current = tui.is_owned_screen() && self.overlay.is_none();
        let composer_visible = current;
        if let Some(completion) = tui.clipboard.poll() {
            if let Some(characters) = self
                .chat_widget
                .finish_clipboard(completion, composer_visible)
            {
                self.transcript_view
                    .show_copy_feedback(&completion.1, characters);
            }
            {
                let mut selection = self.chat_widget.rendered_selection.borrow_mut();
                let crate::rendered_selection::RenderedSelection { view, cells, .. } =
                    &mut *selection;
                view.finish_copy(cells, completion, current);
            }
            let passive = self
                .conversation_frame
                .side_pane()
                .map(|panes| panes.passive_thread);
            for (id, companion) in &mut self.threads.side_companions {
                let visible = current && passive == Some(*id);
                if companion
                    .view
                    .finish_copy(&companion.cells, completion, visible)
                    == Some(true)
                {
                    companion.view.jump_to_latest();
                }
            }
            let parent = self.sidebar_parent();
            let panel_visible = current && self.conversation_frame.panel_area().is_some();
            for (owner, pane) in &mut self.threads.sidebars {
                pane.finish_document_copy(completion, panel_visible && parent == *owner);
            }
            let thread_view = self.thread_views.current_mut();
            let follow = thread_view.transcript_view.finish_copy(
                &thread_view.transcript_cells,
                completion,
                current,
            );
            let pending_exit_key = if current {
                self.backtrack
                    .finish_pending_select_exit_key(completion.0, /*select_mode_closed*/ true)
            } else {
                None
            };
            if follow == Some(true) {
                if self.backtrack.overlay_preview_active {
                    self.close_transcript_overlay(tui);
                }
                self.transcript_view.finish_select_copy();
                self.backtrack.select_exit_key = pending_exit_key;
            }
        }
        let reset = matches!(event, TuiEvent::FocusLost | TuiEvent::Resume);
        if !composer_visible || reset {
            self.chat_widget.cancel_composer_primary();
        }
        if !current || reset {
            self.transcript_view.cancel_primary();
            for companion in self.threads.side_companions.values_mut() {
                companion.view.cancel_primary();
            }
            for pane in self.threads.sidebars.values_mut() {
                pane.cancel_hidden_document_primary(/*visible*/ false);
            }
            self.chat_widget
                .rendered_selection
                .borrow_mut()
                .view
                .cancel_primary();
        }
    }
}
