//! Private, disposable window summaries. A restored index never answers an item
//! request on its own. The rollout scanner must validate it before any replay.

use std::time::Duration;

use codex_protocol::ThreadId;
use codex_protocol::protocol::HistoryPosition;
use codex_rollout::RolloutPrefix;
use codex_thread_store::MementoCheckpoint;

use super::CachedHistory;
use super::HistoryIndex;
use super::Scan;
use super::WindowSummary;
use crate::backend::LocalBackend;

const MAX_SNAPSHOT_BYTES: usize = 64 * 1024;
const CACHE_TIMEOUT: Duration = Duration::from_millis(20);
// Previous summaries did not count image-only records.
const SNAPSHOT_VERSION: u8 = 2;

#[derive(serde::Deserialize)]
struct Snapshot(
    u8,
    MementoCheckpoint,
    Vec<WindowSummary>,
    WindowSummary,
    #[serde(default)] Option<HistoryPosition>,
);

impl LocalBackend {
    pub(super) async fn load_windows(&self, thread: ThreadId) -> Option<CachedHistory> {
        let pool = self.notes.window_pool.as_ref()?;
        let read = sqlx::query_scalar::<_, Vec<u8>>(
            "SELECT snapshot FROM window_index_v1 WHERE thread=? AND session=? AND length(snapshot)<=?",
        )
        .bind(thread.to_string())
        .bind(self.session.to_string())
        .bind(MAX_SNAPSHOT_BYTES as i64)
        .fetch_optional(pool);
        let snapshot = tokio::time::timeout(CACHE_TIMEOUT, read)
            .await
            .ok()?
            .ok()??;
        let (digest, bytes) = snapshot.split_at_checked(32)?;
        let mut hash = RolloutPrefix::default();
        hash.update(bytes);
        if digest != hash.digest() {
            return None;
        }
        let Snapshot(version, checkpoint, windows, current, tail) =
            serde_json::from_slice(bytes).ok()?;
        if version != SNAPSHOT_VERSION {
            return None;
        }
        let bytes = windows
            .iter()
            .map(|(id, _)| id.len() + 2 * size_of::<WindowSummary>())
            .sum();
        Some(CachedHistory {
            thread,
            checkpoint,
            scan: Scan {
                window: Some(current),
                ..Scan::default()
            },
            index: HistoryIndex {
                windows,
                bytes,
                truncated: true,
                tail,
                ..HistoryIndex::default()
            },
        })
    }

    pub(super) async fn save_windows(&self, thread: ThreadId, snapshot: Vec<u8>) {
        let Some(pool) = &self.notes.window_pool else {
            return;
        };
        let write = sqlx::query(
            "INSERT INTO window_index_v1(thread, session, snapshot)
             SELECT ?1, ?2, ?3 WHERE NOT EXISTS (SELECT 1 FROM deleted_threads WHERE id IN (?1, ?2))
             ON CONFLICT(thread) DO UPDATE SET snapshot=excluded.snapshot
             WHERE session=excluded.session AND snapshot<>excluded.snapshot",
        )
        .bind(thread.to_string())
        .bind(self.session.to_string())
        .bind(snapshot)
        .execute(pool);
        let _ = tokio::time::timeout(CACHE_TIMEOUT, write).await;
    }
}

impl CachedHistory {
    pub(super) fn window_snapshot(&self) -> Option<Vec<u8>> {
        let mut snapshot = vec![0; 32];
        if serde_json::to_writer(
            &mut snapshot,
            &(
                SNAPSHOT_VERSION,
                &self.checkpoint,
                &self.index.windows,
                self.scan.window.as_ref()?,
                self.index.tail.or(self.index.next_tail),
            ),
        )
        .is_err()
            || snapshot.len() > MAX_SNAPSHOT_BYTES
        {
            return None;
        }
        let mut hash = RolloutPrefix::default();
        hash.update(&snapshot[32..]);
        snapshot[..32].copy_from_slice(&hash.digest());
        Some(snapshot)
    }
}
