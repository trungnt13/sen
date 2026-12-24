//! Inspect local Board data through the bound thread's read APIs.
use super::*;
use codex_message_board::ChannelQuery;
use codex_message_board::PageRequest;
use codex_message_board::PostQuery;
use codex_message_board::SortDirection;
use std::num::NonZeroU32;

#[tracing::instrument(skip_all)]
pub(super) async fn read(
    thread: &CodexThread,
    id: ThreadId,
    source: Option<&str>,
    page: &mut Page,
) -> Result<Option<String>, JSONRPCErrorError> {
    let Some(board) =
        codex_agent_message_board_host::local_audit_board(thread.thread_extension_data())
    else {
        page.push("No local board bound to this thread.");
        return Ok(None);
    };
    let request = |cursor: Option<&str>| PageRequest {
        cursor: cursor.filter(|s| !s.is_empty()).map(str::to_owned),
        limit: NonZeroU32::new(8).unwrap_or(NonZeroU32::MIN),
    };
    if let Some(cursor) = source.and_then(|s| s.strip_prefix("posts:")) {
        let posts = board
            .search_posts(
                id,
                PostQuery {
                    channel_name: None,
                    author: None,
                    query: None,
                    after_message_id: None,
                    page: request(Some(cursor)),
                    max_chars_per_post: NonZeroU32::MIN,
                },
            )
            .await
            .map_err(|e| internal_error(e.to_string()))?;
        let ids = posts
            .results
            .iter()
            .map(|p| p.metadata.message_id)
            .collect::<Vec<_>>();
        if ids.is_empty() {
            page.push("No posts.");
            return Ok(None);
        }
        let bodies = board
            .read_post_texts_by_id(id, &ids)
            .await
            .map_err(|e| internal_error(e.to_string()))?;
        for (post, body) in posts.results.iter().zip(bodies) {
            let m = &post.metadata;
            page.push(&format!(
                "{} · #{} · {}\nThread {} · post {}",
                m.created_at, m.channel_name, m.author, m.thread_id, m.message_id
            ));
            page.push(&body);
            page.push("");
        }
        return Ok(posts.next_cursor.map(|c| format!("posts:{c}")));
    }
    let channels = board
        .list_channels(
            id,
            ChannelQuery {
                query: None,
                direction: SortDirection::NewestFirst,
                page: request(source),
            },
        )
        .await
        .map_err(|e| internal_error(e.to_string()))?
        .channels;
    page.push("Channels · posts on following pages");
    for channel in channels.results {
        page.push(&format!(
            "#{} · {} posts · {}\n{}",
            channel.channel_name,
            channel.message_count,
            channel.created_by,
            channel.description.unwrap_or_default()
        ));
    }
    Ok(Some(
        channels.next_cursor.unwrap_or_else(|| "posts:".into()),
    ))
}
