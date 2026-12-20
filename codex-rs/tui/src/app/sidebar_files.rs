//! Inventory files and links for the owning conversation without moving its history cursor.

use super::thread_events::ThreadBufferedEvent;
use super::thread_events::is_voice_handoff_item;
use super::*;
use crate::app_server_session::ThreadParamsMode;
use crate::markdown_render::FileLink;
use crate::sidebar_chooser::FileRow;
use crate::terminal_hyperlinks::TerminalHyperlink;
use crate::terminal_hyperlinks::preview_uri;
use crate::terminal_hyperlinks::reader_path;
use codex_app_server_protocol::PatchApplyStatus;
use codex_app_server_protocol::PatchChangeKind;
use codex_app_server_protocol::UserInput;
use codex_utils_path_uri::EnvironmentPathUri;
use codex_utils_path_uri::LegacyAppPathString;
use codex_utils_path_uri::PathUri;
use tokio_util::task::AbortOnDropHandle;

const LINK_SCAN_WIDTH: u16 = 100;

// Keep turn boundaries even for items with no links: the first item of a new
// turn closes the previous one, which can span several reverse-ordered pages.
#[derive(Debug)]
pub(crate) struct SidebarFilePage {
    next_cursor: Option<String>,
    data: Vec<(String, ItemLinks)>,
}

#[derive(Debug)]
enum ItemLinks {
    EnterReview,
    ExitReview,
    Handoff,
    User(Vec<FileEntry>),
    Private(Vec<FileEntry>),
    Visible(Vec<FileRow>),
}

impl SidebarFilePage {
    #[tracing::instrument(level = "trace", skip_all)]
    async fn parse(
        cwd: Option<&PathUri>,
        page: codex_app_server_protocol::ThreadItemsListResponse,
    ) -> Self {
        let mut data = Vec::with_capacity(page.data.len());
        for entry in page.data {
            // Stay in the abortable scan task. Closing the chooser can drop the
            // rest of the page instead of leaving a detached parser running.
            tokio::task::yield_now().await;
            let item = &entry.item.payload;
            let links = match item {
                ThreadItemPayload::EnteredReviewMode { .. } => ItemLinks::EnterReview,
                ThreadItemPayload::ExitedReviewMode { .. } => ItemLinks::ExitReview,
                ThreadItemPayload::UserMessage { .. } if is_voice_handoff_item(item) => {
                    ItemLinks::Handoff
                }
                // Avoid expanding a full cwd per relative link until the rest
                // of this turn establishes whether the item is visible.
                ThreadItemPayload::UserMessage { .. } => {
                    let mut links = Vec::new();
                    visit_item_links(cwd, item, &mut |link| links.push(link));
                    ItemLinks::User(links)
                }
                _ if crate::chatwidget::is_private_realtime_agent_item(item) => {
                    let mut links = Vec::new();
                    visit_item_links(cwd, item, &mut |link| links.push(link));
                    ItemLinks::Private(links)
                }
                _ => {
                    let mut links = Vec::new();
                    newest_item_entries(cwd, item, &mut links);
                    ItemLinks::Visible(links)
                }
            };
            data.push((entry.turn_id, links));
        }
        Self {
            next_cursor: page.next_cursor,
            data,
        }
    }
}

pub(super) struct Files {
    pub(super) entries: Vec<FileRow>,
    by_destination: HashMap<FileRow, usize>,
    // Cached paths and reader opens follow the portion confirmed by the current scan.
    confirmed: usize,
    pub(super) cwd: Option<PathUri>,
    inspect_local_paths: bool,
    pub(super) scan: Option<(uuid::Uuid, AbortOnDropHandle<()>)>,
    // Advance only after a successful page so reopening the chooser can retry a failed request.
    pub(super) next: Option<String>,
    needs_history_cursor: bool,
    seen_cursors: HashSet<String>,
    older_turn: Vec<(String, ItemLinks)>,
    review_mode: bool,
}

impl Files {
    fn new(cwd: Option<PathUri>, next: Option<String>, inspect_local_paths: bool) -> Self {
        Self {
            entries: Vec::new(),
            by_destination: HashMap::new(),
            confirmed: 0,
            cwd,
            inspect_local_paths,
            scan: None,
            next,
            needs_history_cursor: false,
            seen_cursors: HashSet::new(),
            older_turn: Vec::new(),
            review_mode: false,
        }
    }

    pub(super) fn connection_replaced(&mut self) {
        self.scan = None;
        self.needs_history_cursor = true;
        self.confirmed = 0;
        self.seen_cursors.clear();
        self.older_turn.clear();
        self.review_mode = false;
    }

    pub(super) fn apply_page(&mut self, page: SidebarFilePage) -> bool {
        let cursor = self.next.take();
        self.seen_cursors.extend(cursor);
        self.next = page
            .next_cursor
            .filter(|next| !self.seen_cursors.contains(next));
        let mut entries = Vec::new();
        for (turn_id, item) in page.data {
            if self.older_turn.last().is_some_and(|(id, _)| *id != turn_id) {
                self.finish_older_turn(&mut entries);
            }
            if match &item {
                ItemLinks::Visible(rows) => !rows.is_empty(),
                ItemLinks::Private(links) | ItemLinks::User(links) => !links.is_empty(),
                ItemLinks::EnterReview | ItemLinks::ExitReview | ItemLinks::Handoff => true,
            } {
                self.older_turn.push((turn_id, item));
            }
        }
        if self.next.is_none() {
            self.finish_older_turn(&mut entries);
        }
        self.extend_page(entries)
    }

    fn finish_older_turn(&mut self, entries: &mut Vec<FileRow>) {
        let handoff = self
            .older_turn
            .iter()
            .rposition(|(_, item)| matches!(item, ItemLinks::Handoff));
        for (index, (_, item)) in self.older_turn.drain(..).enumerate() {
            match item {
                ItemLinks::ExitReview => self.review_mode = true,
                ItemLinks::EnterReview => self.review_mode = false,
                ItemLinks::Handoff => {}
                ItemLinks::User(_) if self.review_mode => {}
                ItemLinks::Private(_) if handoff.is_some_and(|handoff| index < handoff) => {}
                ItemLinks::User(links) | ItemLinks::Private(links) => {
                    entries.extend(
                        links
                            .into_iter()
                            .rev()
                            .filter_map(|entry| entry.resolve(self.cwd.as_ref())),
                    );
                }
                ItemLinks::Visible(links) => entries.extend(links),
            }
        }
    }

    pub(super) fn extend(&mut self, entries: impl IntoIterator<Item = FileRow>) -> bool {
        let start = self.entries.len();
        for entry in entries {
            if self.by_destination.contains_key(&entry) {
                continue;
            }
            // Keep unresolved links, including paths on another host.
            if self.is_local_directory(&entry) {
                continue;
            }
            self.by_destination
                .insert(entry.clone(), self.entries.len());
            self.entries.push(entry);
        }
        self.entries.len() != start
    }

    fn is_local_directory(&self, row: &FileRow) -> bool {
        self.inspect_local_paths
            && matches!(row, FileRow::Link(path) if Path::new(path).is_absolute() && Path::new(path).is_dir())
    }

    fn promote(&mut self, entries: impl IntoIterator<Item = FileRow>) -> bool {
        self.merge_history(/*start*/ 0, entries)
    }

    pub(super) fn extend_page(&mut self, entries: Vec<FileRow>) -> bool {
        if self.confirmed == self.entries.len() {
            let changed = self.extend(entries);
            self.confirmed = self.entries.len();
            return changed;
        }
        self.merge_history(self.confirmed, entries)
    }

    fn merge_history(&mut self, start: usize, entries: impl IntoIterator<Item = FileRow>) -> bool {
        // A refresh often repeats just the visible head of a much larger paged inventory.
        let mut incoming = entries.into_iter().peekable();
        let mut next = start;
        while let Some(row) = incoming.peek() {
            let Some(&index) = self.by_destination.get(row) else {
                break;
            };
            if index > next {
                break;
            }
            if index == next && !self.is_local_directory(row) {
                next += 1;
            }
            incoming.next();
        }
        self.confirmed = self.confirmed.max(next);
        if incoming.peek().is_none() {
            return false;
        }

        let previous = self.entries.split_off(next);
        let (confirmed, cached) = previous.split_at(self.confirmed - next);
        self.by_destination.retain(|_, index| *index < next);
        self.extend(incoming);
        self.restore(confirmed);
        self.confirmed = self.entries.len();
        self.restore(cached);
        self.entries[next..] != previous
    }

    // Restoring a known row doesn't need another filesystem check.
    fn restore(&mut self, rows: &[FileRow]) {
        for row in rows {
            if !self.by_destination.contains_key(row) {
                self.by_destination.insert(row.clone(), self.entries.len());
                self.entries.push(row.clone());
            }
        }
    }
}

fn promote_files(
    pane: &mut super::sidebar::SidebarPane,
    entries: impl IntoIterator<Item = FileRow>,
) -> bool {
    let selected = pane.chat_tabs().file(pane.choice).cloned();
    let Some(files) = pane.files.as_mut() else {
        return false;
    };
    if !files.promote(entries) {
        return false;
    }
    pane.restore_file_selection(selected.as_ref());
    pane.tabs_revision += 1;
    true
}

impl super::sidebar::SidebarPane {
    pub(super) fn restore_file_selection(&mut self, row: Option<&FileRow>) {
        if let Some(index) = row.and_then(|row| self.files.as_ref()?.by_destination.get(row)) {
            self.choice = self.chat_tabs().file_start() + index;
        }
    }
}

fn valid_path(path: &str) -> bool {
    !path.is_empty() && path.len() <= 4096 && !path.chars().any(char::is_control)
}

fn resolve(cwd: Option<&PathUri>, link: FileLink) -> Option<FileRow> {
    if !valid_path(&link.path) {
        return None;
    }
    let Some(cwd) = cwd else {
        return Some(FileRow::Link(link.path));
    };
    if cwd.infer_path_convention() == Some(codex_utils_path_uri::PathConvention::Posix)
        && link.is_simple_posix_path()
    {
        if link.path.starts_with('/') {
            return Some(FileRow::Link(link.path));
        }
        // Simple relative paths have no parents or empty components. Decode
        // only the base; the document path already contains native bytes.
        if !cwd.is_opaque()
            && let Ok(base) = urlencoding::decode(cwd.encoded_path().trim_end_matches('/'))
        {
            if base.len() >= 4096 {
                return None;
            }
            let mut path = String::with_capacity(base.len() + 1 + link.path.len());
            path.push_str(&base);
            for part in link.path.split('/').filter(|part| *part != ".") {
                path.push('/');
                path.push_str(part);
            }
            return (path.len() <= 4096).then_some(FileRow::Link(path));
        }
    }
    let path = LegacyAppPathString::from_string(link.path)
        .resolve_against(cwd, /*user_home_dir*/ None)
        .ok()?;
    if path.to_url().has_host() {
        return None;
    }
    let path = path.inferred_native_path_string();
    (path.len() <= 4096).then_some(FileRow::Link(path))
}

/// A completed edit can come from a different executor or a nested patch cwd.
fn server_path(path: &Path, registered: Option<&PathUri>, cwd: Option<&PathUri>) -> Option<String> {
    let uri = match registered {
        Some(uri) => uri.clone(),
        None => LegacyAppPathString::from_string(path.to_str()?).to_inferred_path_uri()?,
    };
    server_reader_path(cwd, &preview_uri(uri)?)
}

fn server_reader_path(cwd: Option<&PathUri>, uri: &PathUri) -> Option<String> {
    if cwd.is_some_and(|dir| dir.infer_path_convention() != uri.infer_path_convention()) {
        return None;
    }
    reader_path(uri).filter(|name| valid_path(name))
}

#[derive(Debug)]
enum FileEntry {
    Document(FileLink),
    Ready(FileRow),
}

impl FileEntry {
    fn resolve(self, cwd: Option<&PathUri>) -> Option<FileRow> {
        match self {
            Self::Document(link) => resolve(cwd, link),
            Self::Ready(row) => Some(row),
        }
    }
}

fn visit_item_links(
    cwd: Option<&PathUri>,
    item: &ThreadItemPayload,
    found: &mut dyn FnMut(FileEntry),
) {
    let mut markdown = |text: &str| {
        for file in crate::markdown_render::file_links(text, /*cwd*/ None) {
            found(FileEntry::Document(file));
        }
    };
    match item {
        ThreadItemPayload::AgentMessage { text, .. } => markdown(text),
        ThreadItemPayload::Plan { text, .. } => markdown(text),
        ThreadItemPayload::UserMessage { content, .. }
            if crate::chatwidget::realtime_delegation_input(content).is_none() =>
        {
            for input in content {
                if let UserInput::Text { text, .. } = input {
                    markdown(text);
                }
            }
        }
        ThreadItemPayload::FileChange {
            changes,
            status: PatchApplyStatus::Completed,
            ..
        } => {
            for change in changes {
                let (path, uri) = match &change.kind {
                    PatchChangeKind::Delete => continue,
                    PatchChangeKind::Update {
                        move_path: Some(path),
                        move_path_uri,
                    } => (path.as_path(), move_path_uri.as_ref()),
                    PatchChangeKind::Add
                    | PatchChangeKind::Update {
                        move_path: None, ..
                    } => (Path::new(&change.path), change.path_uri.as_ref()),
                };
                // A bare rename destination inherits the source's executor.
                let owner = uri.or(change.path_uri.as_ref());
                let row = match owner.map(EnvironmentPathUri::environment_id) {
                    Some("local") => {
                        server_path(path, uri.map(EnvironmentPathUri::path), cwd).map(FileRow::Link)
                    }
                    Some(_) => continue,
                    None => path
                        .to_str()
                        .filter(|name| valid_path(name))
                        .map(|name| FileRow::Unowned(name.to_owned())),
                };
                if let Some(row) = row {
                    found(FileEntry::Ready(row));
                }
            }
        }
        ThreadItemPayload::ImageGeneration(image) if image.status == "completed" => {
            if let Some(uri) = crate::history_cell::saved_image_preview(image)
                && let Some(path) = server_reader_path(cwd, &uri)
            {
                found(FileEntry::Ready(FileRow::Link(path)));
            }
        }
        _ => {}
    }
}

fn item_entries(cwd: Option<&PathUri>, item: &ThreadItemPayload, entries: &mut Vec<FileRow>) {
    visit_item_links(cwd, item, &mut |entry| entries.extend(entry.resolve(cwd)));
}

fn newest_item_entries(
    cwd: Option<&PathUri>,
    item: &ThreadItemPayload,
    entries: &mut Vec<FileRow>,
) {
    let start = entries.len();
    item_entries(cwd, item, entries);
    entries[start..].reverse();
}

impl App {
    pub(super) async fn refresh_sidebar_files(
        &mut self,
        server: &AppServerSession,
        parent: ThreadId,
    ) {
        // Until replay finishes, the rendered cells can still belong to the previous thread.
        if server.thread_params_mode() == ThreadParamsMode::Cloud
            || self.pending_thread_switch_resets != 0
            || self.current_displayed_thread_id() != Some(parent)
        {
            return;
        }
        let Some(channel) = self.threads.thread_event_channels.get(&parent) else {
            return;
        };
        let mut entries = Vec::new();
        let (cwd, inspect_local_paths, file_preview_unavailable) = {
            let store = channel.store.lock().await;
            let Some(session) = &store.session else {
                return;
            };
            let cwd = session
                .default_environment_cwd
                .as_ref()
                .filter(|environment| environment.is_server_local)
                .and_then(|environment| environment.path.to_inferred_path_uri());
            let inspect_local_paths =
                server.thread_params_mode() == ThreadParamsMode::Embedded && cwd.is_some();
            // Index once while the store is locked instead of searching every
            // turn again for each completion. Typed-only chats allocate no keys.
            let delegated = store
                .realtime_delegated_ids(&store.turns)
                .collect::<HashSet<_>>();
            for event in store.buffer.iter().rev() {
                if let ThreadBufferedEvent::Notification(event) = event
                    && let ServerNotification::ItemCompleted(item) = event.as_ref()
                    // User messages already contribute through their visible transcript cells.
                    && !matches!(item.item.payload, ThreadItemPayload::UserMessage { .. })
                    && (!delegated.contains(item.turn_id.as_str())
                        || !crate::chatwidget::is_private_realtime_agent_item(&item.item.payload))
                {
                    let start = entries.len();
                    visit_item_links(cwd.as_ref(), &item.item.payload, &mut |link| {
                        entries.push(link)
                    });
                    entries[start..].reverse();
                }
            }
            let hidden = super::history_pagination::hidden_review_item_ids(&store.turns);
            for turn in store.turns.iter().rev() {
                let start = entries.len();
                let mut voice = delegated.contains(turn.id.as_str())
                    && !turn.item_payloads().any(is_voice_handoff_item);
                for item in turn.item_payloads() {
                    voice |= is_voice_handoff_item(item);
                    if !hidden.contains(&(turn.id.as_str(), item.id()))
                        && (!voice || !crate::chatwidget::is_private_realtime_agent_item(item))
                    {
                        visit_item_links(cwd.as_ref(), item, &mut |link| entries.push(link));
                    }
                }
                entries[start..].reverse();
            }
            let file_preview_unavailable =
                if session.windows_sandbox_host != WindowsSandboxHost::Local {
                    Some("Requires workspace on server host")
                } else if server.app_server_platform_family() == Some("windows")
                    || (cfg!(windows) && !server.uses_remote_workspace())
                    || cwd.as_ref().and_then(PathUri::infer_path_convention)
                        != Some(codex_utils_path_uri::PathConvention::Posix)
                {
                    Some("Preview unavailable on Windows")
                } else {
                    None
                };
            (cwd, inspect_local_paths, file_preview_unavailable)
        };
        let active = self
            .chat_widget
            .active_cell_transcript_hyperlink_lines(LINK_SCAN_WIDTH)
            .unwrap_or_default();
        let visible_links = self
            .thread_views
            .current()
            .transcript_cells
            .iter()
            .flat_map(|cell| {
                let item = cell.as_any();
                let documents = if let Some(reply) =
                    item.downcast_ref::<crate::history_cell::AgentMarkdownCell>()
                {
                    reply.paragraph_documents(cwd.as_ref())
                } else if let Some(prompt) =
                    item.downcast_ref::<crate::history_cell::UserHistoryCell>()
                {
                    prompt.paragraph_documents()
                } else if item.is::<crate::history_cell::AgentMessageCell>()
                    || item.is::<crate::history_cell::ProposedPlanCell>()
                    || item.is::<crate::history_cell::ProposedPlanStreamCell>()
                    || item.is::<crate::history_cell::DeliveredPromptCell>()
                {
                    None
                } else {
                    // Don't render tool output just to inventory the conversation.
                    return Vec::new();
                };
                documents.unwrap_or_else(|| {
                    cell.transcript_hyperlink_lines(LINK_SCAN_WIDTH)
                        .into_iter()
                        .flat_map(|line| line.hyperlinks)
                        .filter_map(TerminalHyperlink::into_document)
                        .collect()
                })
            });
        let active_links = active
            .into_iter()
            .flat_map(|line| line.hyperlinks)
            .filter_map(TerminalHyperlink::into_document);
        let pane = self.threads.sidebars.entry(Some(parent)).or_default();
        pane.file_preview_unavailable = file_preview_unavailable;
        if pane.files.as_ref().is_some_and(|files| files.cwd != cwd) {
            pane.clear_files();
        }
        let files = pane.files.get_or_insert_with(|| {
            Files::new(
                cwd.clone(),
                server.older_item_cursor(parent).map(str::to_owned),
                inspect_local_paths,
            )
        });
        if std::mem::take(&mut files.needs_history_cursor) {
            // Resume may have missed files between the cached and newly hydrated windows.
            files.next = server.older_item_cursor(parent).map(str::to_owned);
        }
        let opened = pane
            .opened_files
            .iter()
            .map(|path| FileRow::Link(path.inferred_native_path_string()))
            .collect::<Vec<_>>();
        promote_files(
            pane,
            // Resolve the collected paths only after releasing the thread store.
            active_links
                .rev()
                .map(FileEntry::Document)
                .chain(entries)
                .chain(visible_links.rev().map(FileEntry::Document))
                .filter_map(|entry| entry.resolve(cwd.as_ref())),
        );
        let Some(files) = pane.files.as_mut() else {
            return;
        };
        if files.extend(opened) {
            pane.tabs_revision += 1;
        }
        self.start_sidebar_files_scan(server, parent);
    }

    pub(super) fn start_sidebar_files_scan(&mut self, server: &AppServerSession, parent: ThreadId) {
        // Check the owner again after every page before issuing the next one.
        if self.current_displayed_thread_id() != Some(parent) || self.chooser_focus().is_none() {
            return;
        }
        let Some(files) = self
            .threads
            .sidebars
            .get_mut(&Some(parent))
            .and_then(|pane| pane.files.as_mut())
        else {
            return;
        };
        if files.scan.is_some() {
            return;
        }
        let Some(cursor) = files.next.clone() else {
            return;
        };
        let request = uuid::Uuid::new_v4();
        let tx = self.app_event_tx.clone();
        let cwd = files.cwd.clone();
        let mut view = server.request_view();
        let task = tokio::spawn(async move {
            let page = match view
                .thread_items_page(
                    parent,
                    /*turn_id*/ None,
                    Some(cursor),
                    /*limit*/ 100,
                )
                .await
            {
                Ok(page) => Some(SidebarFilePage::parse(cwd.as_ref(), page).await),
                Err(_) => None,
            };
            tx.send(AppEvent::SidebarFilesLoaded {
                backend_id: view.backend_id(),
                parent,
                request,
                page,
            });
        });
        files.scan = Some((request, AbortOnDropHandle::new(task)));
    }

    pub(super) fn notice_sidebar_file_item(
        &mut self,
        thread: ThreadId,
        notification: &ServerNotification,
    ) {
        if let ServerNotification::ItemCompleted(item) = notification
            && matches!(
                item.item.payload,
                ThreadItemPayload::FileChange { .. } | ThreadItemPayload::ImageGeneration(_)
            )
            && let Some(pane) = self.threads.sidebars.get_mut(&Some(thread))
            && let Some(files) = pane.files.as_ref()
        {
            let mut entries = Vec::new();
            newest_item_entries(files.cwd.as_ref(), &item.item.payload, &mut entries);
            if !entries.is_empty() && promote_files(pane, entries) {
                self.chat_widget.request_redraw();
            }
        }
    }
}

#[cfg(test)]
#[path = "sidebar_files_tests.rs"]
mod tests;
