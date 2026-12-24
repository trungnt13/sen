//! Initializes the thread allocator and active window from rollout history.

use codex_protocol::ContextWindowId;
use codex_thread_context_ids::ThreadContextIds;

use crate::InitialHistory;
use crate::RolloutItem;

/// Ready-to-use allocator and the window it starts or resumes.
pub struct InitialContextIds {
    pub context_ids: ThreadContextIds,
    pub initial_window_id: ContextWindowId,
    /// A resumed fork's newest checkpoint was written by its source thread, which owns
    /// that window.
    pub inherited_checkpoint: bool,
}

impl InitialHistory {
    /// Initializes the allocator and active window from the history the thread will replay.
    /// On resume, use the snapshot validated by the rollout writer. For fixtures use
    /// `codex_thread_context_ids_test_support::thread_context_ids()`.
    pub fn initialize_context_ids(&self) -> InitialContextIds {
        let mut inherited_checkpoint = false;
        // A resume already owns its window.
        let resumed_window = match self {
            InitialHistory::Resumed(resumed) => {
                let id = resumed.conversation_id;
                let records = &resumed.history;
                inherited_checkpoint = records
                    .iter()
                    .rev()
                    .find_map(|record| match record {
                        RolloutItem::Compacted(checkpoint) => Some(checkpoint),
                        _ => None,
                    })
                    .and_then(|checkpoint| checkpoint.resume_metadata.as_ref())
                    .and_then(|metadata| metadata.dynamic_tools.as_ref())
                    .is_some_and(|tools| tools.thread_id != id);
                records.iter().rev().find_map(|record| match record {
                    RolloutItem::Compacted(checkpoint) if !inherited_checkpoint => {
                        checkpoint.window_id.as_ref()?.validated()
                    }
                    RolloutItem::SessionMeta(meta) if meta.meta.id == id => {
                        meta.meta.context_window.as_ref()?.window_id.validated()
                    }
                    _ => None,
                })
            }
            InitialHistory::New | InitialHistory::Cleared | InitialHistory::Forked(_) => None,
        };
        let context_ids = context_ids_from_rollout(self.get_rollout_items());
        let initial_window_id = resumed_window.unwrap_or_else(|| context_ids.next_window());
        InitialContextIds {
            context_ids,
            initial_window_id,
            inherited_checkpoint,
        }
    }
}

/// Creates an allocator without allocating a window, for isolated rollout reconstruction.
pub fn context_ids_from_rollout(_records: &[RolloutItem]) -> ThreadContextIds {
    ThreadContextIds::for_thread()
}
