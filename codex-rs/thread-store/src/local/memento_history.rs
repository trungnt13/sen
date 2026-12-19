//! Scans owned original records without loading model replay or the transcript projection.

use std::io;
use std::io::BufRead;
use std::io::BufReader;
use std::io::Read;
use std::io::Seek;

use codex_protocol::ThreadId;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::ThreadHistoryMode;
use codex_rollout::ResponseItemEnvelope;
use codex_rollout::RolloutForwardReader;
use codex_rollout::RolloutItem;
use codex_rollout::open_rollout_forward_reader;
use codex_rollout::parse_rollout_line_bytes;

use super::LocalThreadStore;
use super::live_writer;
use super::original_history::complete_end;
use super::rollout_lineage::RolloutLineageSegment;
use super::thread_rollout_resolver;
use crate::ThreadStoreError;
use crate::ThreadStoreResult;

/// One record in the thread's own recoverable context history.
pub enum MementoHistoryRecord {
    Window(String),
    Item {
        id: String,
        item: ResponseItemEnvelope,
    },
}

impl LocalThreadStore {
    /// Visits persisted context history in order, without retaining its payloads.
    /// The caller must authorize the target thread before scanning.
    #[tracing::instrument(level = "trace", skip_all)]
    pub async fn scan_memento_history<T: Send + 'static>(
        &self,
        thread_id: ThreadId,
        mut output: T,
        mut visit: impl FnMut(&mut T, MementoHistoryRecord) + Send + 'static,
    ) -> ThreadStoreResult<T> {
        let resolved = {
            let _guard = self.live_writer_locks.lock(thread_id).await;
            if let Ok((recorder, _, _)) = live_writer::live_writer_parts(self, thread_id).await {
                recorder.flush().await.map_err(history_error)?;
            }
            thread_rollout_resolver::resolve_current_including_archived(self, thread_id)
                .await?
                .ok_or(ThreadStoreError::ThreadNotFound { thread_id })?
        };
        let meta = match resolved.session_meta {
            Some(meta) => meta,
            None => {
                codex_rollout::read_session_meta_line(&resolved.path)
                    .await
                    .map_err(history_error)?
                    .meta
            }
        };
        let segments = match meta.history_mode {
            ThreadHistoryMode::Legacy => vec![(resolved.rollout_id, resolved.path, None)],
            ThreadHistoryMode::Paginated => self
                .resolve_rollout_lineage(thread_id, Some(resolved.path))
                .await?
                .segments
                .into_iter()
                .map(|segment: RolloutLineageSegment| {
                    (segment.rollout_id, segment.rollout_path, segment.end)
                })
                .collect(),
        };
        let (stop, keep_running) = tokio::sync::oneshot::channel::<()>();
        let result = tokio::task::spawn_blocking(move || {
            let mut active_window = None;
            for (rollout_id, path, cutoff) in segments {
                let mut source = open_rollout_forward_reader(&path, || stop.is_closed())?;
                let compressed_to_eof =
                    cutoff.is_none() && matches!(&source, RolloutForwardReader::Compressed(_));
                let end = match (cutoff, &mut source) {
                    (Some(end), _) => end.end_byte_offset,
                    (None, RolloutForwardReader::Plain(file)) => {
                        let end = complete_end(file)?;
                        file.rewind()?;
                        end
                    }
                    (None, RolloutForwardReader::Compressed(_)) => u64::MAX,
                };
                let mut reader = BufReader::new(source.take(end));
                let mut bytes = Vec::new();
                reader.read_until(b'\n', &mut bytes)?;
                if compressed_to_eof && !bytes.ends_with(b"\n") {
                    return Err(io::Error::other("original history has no complete record"));
                }
                let line = parse_record(&bytes)?;
                let RolloutItem::SessionMeta(meta) = line.item else {
                    return Err(io::Error::other("missing session header"));
                };
                // A fork can supply model context without granting access to the
                // source thread's discarded windows. A same-owner revert is not a fork.
                if meta.meta.id != thread_id {
                    continue;
                }
                let paginated = meta.meta.history_mode == ThreadHistoryMode::Paginated;
                // Copied forks can retain source windows under the destination
                // header, even after a legacy rollout is migrated to paginated.
                if meta.meta.forked_from_id.is_some()
                    && (!paginated
                        || (meta.meta.history_base.is_none()
                            && meta.meta.subagent_history_start_ordinal.is_none()))
                {
                    return Err(io::Error::other("fork has no owned history boundary"));
                }
                let first = meta
                    .meta
                    .history_base
                    .map_or(0, |base| base.end_ordinal_exclusive);
                if paginated && line.ordinal != Some(first) {
                    return Err(io::Error::other("invalid history header ordinal"));
                }
                let mut next = first
                    .checked_add(1)
                    .ok_or_else(|| io::Error::other("history ordinal overflow"))?;
                if active_window.is_none() {
                    let id = meta
                        .meta
                        .context_window
                        .as_ref()
                        .and_then(|window| window.window_id.validated())
                        .map_or_else(
                            || format!("local:{rollout_id}:initial"),
                            |id| id.to_string(),
                        );
                    active_window = Some(id.clone());
                    visit(&mut output, MementoHistoryRecord::Window(id));
                }
                loop {
                    if stop.is_closed() {
                        return Err(io::Error::other("scan cancelled"));
                    }
                    bytes.clear();
                    if reader.read_until(b'\n', &mut bytes)? == 0 {
                        break;
                    }
                    // A clean compressed EOF can leave the final JSONL record incomplete.
                    if compressed_to_eof && !bytes.ends_with(b"\n") {
                        break;
                    }
                    let line = parse_record(&bytes)?;
                    if paginated && line.ordinal != Some(next) {
                        return Err(io::Error::other("noncontiguous rollout history"));
                    }
                    let ordinal = next;
                    next = next
                        .checked_add(1)
                        .ok_or_else(|| io::Error::other("history ordinal overflow"))?;
                    if meta
                        .meta
                        .subagent_history_start_ordinal
                        .is_some_and(|start| ordinal < start)
                    {
                        continue;
                    }
                    match line.item {
                        RolloutItem::Compacted(checkpoint) => {
                            let id = checkpoint
                                .window_id
                                .as_ref()
                                .and_then(|id| id.validated())
                                .map_or_else(
                                    || format!("local:{rollout_id}:{ordinal}"),
                                    |id| id.to_string(),
                                );
                            if active_window.as_ref() != Some(&id) {
                                if paginated
                                    && let Some(previous) = checkpoint
                                        .previous_window_id
                                        .as_ref()
                                        .and_then(|id| id.validated())
                                    && active_window.as_ref().is_some_and(|active| {
                                        !active.starts_with("local:")
                                            && *active != previous.to_string()
                                    })
                                {
                                    return Err(io::Error::other(
                                        "missing context window boundary",
                                    ));
                                }
                                active_window = Some(id.clone());
                                visit(&mut output, MementoHistoryRecord::Window(id));
                            }
                        }
                        RolloutItem::EventMsg {
                            event: EventMsg::ThreadRolledBack(_),
                            ..
                        } => {
                            return Err(io::Error::other("history contains a legacy rollback"));
                        }
                        RolloutItem::ResponseItem(item) => visit(
                            &mut output,
                            MementoHistoryRecord::Item {
                                id: format!("{rollout_id}:{ordinal}"),
                                item,
                            },
                        ),
                        _ => {}
                    }
                }
                if let Some(cutoff) = cutoff
                    && (reader.get_ref().limit() != 0 || next != cutoff.end_ordinal_exclusive)
                {
                    return Err(io::Error::other("history ended before its cutoff"));
                }
                if cutoff.is_none()
                    && meta
                        .meta
                        .subagent_history_start_ordinal
                        .is_some_and(|start| next < start)
                {
                    return Err(io::Error::other("history ended before the child boundary"));
                }
            }
            Ok(output)
        })
        .await;
        drop(keep_running);
        result
            .map_err(|_| history_error(io::Error::other("scan worker failed")))?
            .map_err(history_error)
    }
}

fn parse_record(bytes: &[u8]) -> io::Result<codex_rollout::RolloutLine> {
    if !bytes.ends_with(b"\n") {
        return Err(io::Error::other("incomplete rollout history record"));
    }
    parse_rollout_line_bytes(bytes).map_err(|_| io::Error::other("invalid rollout history record"))
}

fn history_error(err: io::Error) -> ThreadStoreError {
    ThreadStoreError::Internal {
        message: format!("cannot read local context history: {err}"),
    }
}
