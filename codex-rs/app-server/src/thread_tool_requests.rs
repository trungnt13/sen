//! Typed history queries used by both sets of local thread tools.

use codex_app_server_protocol::SortDirection;
use codex_app_server_protocol::ThreadItemsListCursor;
use codex_app_server_protocol::ThreadItemsListParams;
use codex_app_server_protocol::ThreadListParams;
use codex_app_server_protocol::ThreadSortKey;
use codex_app_server_protocol::ThreadTurnsListParams;
use codex_app_server_protocol::TurnItemsView;

pub fn list(cursor: Option<String>, limit: u32, archived: bool) -> ThreadListParams {
    ThreadListParams {
        cursor,
        limit: Some(limit),
        sort_key: Some(ThreadSortKey::UpdatedAt),
        sort_direction: Some(SortDirection::Desc),
        current_account_only: true,
        model_providers: Some(Vec::new()),
        archived: Some(archived),
        use_state_db_only: true,
        include_attached_threads: false,
        included_thread_ids: None,
        excluded_thread_ids: None,
        attached_to_thread_id: None,
        originators: None,
        source_kinds: None,
        section_id: None,
        project_id: None,
        cwd: None,
        search_term: None,
        parent_thread_id: None,
        ancestor_thread_id: None,
    }
}

pub fn turns(
    thread_id: String,
    cursor: Option<String>,
    limit: u32,
    items_view: TurnItemsView,
) -> ThreadTurnsListParams {
    ThreadTurnsListParams {
        thread_id,
        cursor,
        limit: Some(limit),
        sort_direction: Some(SortDirection::Desc),
        items_view: Some(items_view),
        defer_images: false,
    }
}

pub fn items(
    thread_id: String,
    turn_id: &str,
    cursor: Option<String>,
    limit: u32,
) -> ThreadItemsListParams {
    ThreadItemsListParams {
        thread_id,
        turn_id: Some(turn_id.to_owned()),
        limit: Some(limit),
        cursor: cursor.map(ThreadItemsListCursor::Opaque),
        sort_direction: Some(SortDirection::Desc),
        defer_output: None,
        defer_images: false,
    }
}
