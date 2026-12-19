//! Scans owned original records without loading model replay or the transcript projection.

use std::io;
use std::io::BufRead;
use std::io::BufReader;
use std::io::Read;
use std::io::Seek;
use std::path::PathBuf;
use std::sync::Arc;

use codex_protocol::ThreadId;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::HistoryPosition;
use codex_protocol::protocol::ThreadHistoryMode;
use codex_rollout::ResponseItemEnvelope;
use codex_rollout::RolloutForwardReader;
use codex_rollout::RolloutItem;
use codex_rollout::RolloutPrefix;
use codex_rollout::open_rollout_forward_reader;
use codex_rollout::parse_rollout_line_bytes;
use codex_rollout::read_complete_rollout_record;

use super::LocalThreadStore;
use super::live_writer;
use super::original_history::complete_end;
use super::rollout_lineage::RolloutLineageSegment;
use super::thread_rollout_resolver;
use crate::ThreadStoreError;
use crate::ThreadStoreResult;

const MAX_CACHED_ANCESTORS: usize = 32;

type Segment = (ThreadId, PathBuf, Option<HistoryPosition>);

#[derive(PartialEq, Eq)]
struct AncestorRevision {
    rollout: ThreadId,
    cutoff: HistoryPosition,
    revision: String,
}

/// Proof of a successful scan of the selected rollout and its ancestors. No recovered content is stored here.
#[derive(Clone)]
pub struct MementoCheckpoint {
    thread: ThreadId,
    rollout: ThreadId,
    ancestors: Arc<[AncestorRevision]>,
    revision: Option<String>,
    window: String,
    next: u64,
    seen: bool,
    paginated: bool,
    plain: Option<(u64, [u8; 32])>,
}

/// One record in the thread's own recoverable context history.
pub enum MementoHistoryRecord {
    /// The caller can replay its index for the supplied checkpoint before visiting the tail.
    Resume,
    /// This source cannot produce a reusable checkpoint. Stream without indexing.
    Uncached,
    Window(String),
    Item {
        rollout_id: ThreadId,
        ordinal: u64,
        item: ResponseItemEnvelope,
    },
}

impl LocalThreadStore {
    /// Validate the complete history before allowing reset, including any newly written tail.
    #[tracing::instrument(level = "trace", skip_all)]
    pub async fn memento_history_readable(&self, thread_id: ThreadId) -> ThreadStoreResult<bool> {
        let coordination = self.live_writer_locks.coordination(thread_id).await;
        let checkpoint = coordination.memento.lock().await.clone();
        let seen_before = checkpoint.as_ref().is_some_and(|prior| prior.seen);
        let (seen, _) = self
            .scan_memento_history(
                thread_id,
                checkpoint,
                /*output*/ false,
                move |seen, record| match record {
                    MementoHistoryRecord::Resume => *seen = seen_before,
                    MementoHistoryRecord::Window(_) | MementoHistoryRecord::Uncached => {}
                    MementoHistoryRecord::Item { .. } => *seen = true,
                },
            )
            .await?;
        Ok(seen)
    }

    /// Visits persisted context history in order, without retaining its payloads.
    /// The caller must authorize the target thread before scanning.
    #[tracing::instrument(level = "trace", skip_all)]
    pub async fn scan_memento_history<T: Send + 'static>(
        &self,
        thread_id: ThreadId,
        previous: Option<MementoCheckpoint>,
        mut output: T,
        mut visit: impl FnMut(&mut T, MementoHistoryRecord) + Send + 'static,
    ) -> ThreadStoreResult<(T, Option<MementoCheckpoint>)> {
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
        let expected_paginated = meta.history_mode == ThreadHistoryMode::Paginated;
        let segments: Vec<Segment> = match meta.history_mode {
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
        let segments: Arc<[Segment]> = segments.into();
        let Some(((leaf_rollout, leaf, None), ancestors)) = segments.split_last() else {
            return Err(history_error(io::Error::other("missing history leaf")));
        };
        let revisions: Option<Arc<[AncestorRevision]>> =
            ancestor_revisions(ancestors).await.map(Arc::from);
        let revision = if revisions.is_some() {
            super::history_revision::read(leaf).await
        } else {
            None
        };
        let leaf_rollout = *leaf_rollout;
        let scan_segments = Arc::clone(&segments);
        let (stop, keep_running) = tokio::sync::oneshot::channel::<()>();
        let result = tokio::task::spawn_blocking(move || {
            if revision.is_none() {
                visit(&mut output, MementoHistoryRecord::Uncached);
            }
            let prior = previous.as_ref().filter(|old| {
                revision.is_some()
                    && old.thread == thread_id
                    && old.rollout == leaf_rollout
                    && revisions.as_deref() == Some(old.ancestors.as_ref())
            });
            if let Some(old) = prior
                && old.revision == revision
            {
                // The exact revision already proves the prior byte boundary.
                visit(&mut output, MementoHistoryRecord::Resume);
                return Ok((output, Some(old.clone())));
            }
            let cancelled = || stop.is_closed();
            let mut append = None;
            if let Some(old) = prior
                && let Some((length, digest)) = old.plain
                && let Some((_, leaf, _)) = scan_segments.last()
            {
                let mut source = open_rollout_forward_reader(leaf, cancelled)?;
                if let RolloutForwardReader::Plain(file) = &mut source {
                    let end = complete_end(file)?;
                    file.rewind()?;
                    let mut prefix = RolloutPrefix::default();
                    if length <= end && prefix.resume(file, length, &digest)? {
                        append = Some((source, end, length, prefix, old));
                    }
                }
            }
            let mut active_window = None;
            let mut checkpoint = None;
            let mut seen = false;
            for (position, (rollout_id, path, cutoff)) in scan_segments.iter().enumerate() {
                let cutoff = *cutoff;
                if cutoff.is_some() && append.is_some() {
                    continue;
                }
                let (source, end, offset, prefix, resume) =
                    if let Some((source, end, offset, prefix, old)) = append.take() {
                        (source, end, offset, prefix, Some(old))
                    } else {
                        let mut source = open_rollout_forward_reader(path, cancelled)?;
                        let end = match (cutoff, &mut source) {
                            (Some(end), _) => end.end_byte_offset,
                            (None, RolloutForwardReader::Plain(file)) => {
                                let end = complete_end(file)?;
                                file.rewind()?;
                                end
                            }
                            (None, RolloutForwardReader::Compressed(_)) => u64::MAX,
                        };
                        (source, end, 0, RolloutPrefix::default(), None)
                    };
                let compressed_to_eof =
                    cutoff.is_none() && matches!(&source, RolloutForwardReader::Compressed(_));
                let hash_plain = cutoff.is_none()
                    && revision.is_some()
                    && matches!(source, RolloutForwardReader::Plain(_));
                let mut reader = BufReader::with_capacity(
                    /*capacity*/ 64 * 1024,
                    FingerprintedRead {
                        source: source.take(end - offset),
                        prefix: hash_plain.then_some(prefix),
                    },
                );
                let mut bytes = Vec::new();
                let (paginated, mut next, start) = if let Some(old) = resume {
                    active_window = Some(old.window.clone());
                    seen = old.seen;
                    visit(&mut output, MementoHistoryRecord::Resume);
                    // The previous scan reached the child's owned boundary.
                    (old.paginated, old.next, None)
                } else {
                    if compressed_to_eof {
                        if !read_complete_rollout_record(&mut reader, &mut bytes)? {
                            return Err(io::Error::other(
                                "original history has no complete record",
                            ));
                        }
                    } else {
                        reader.read_until(b'\n', &mut bytes)?;
                    }
                    let line = parse_record(&bytes)?;
                    let RolloutItem::SessionMeta(meta) = line.item else {
                        return Err(io::Error::other("missing session header"));
                    };
                    let paginated = meta.meta.history_mode == ThreadHistoryMode::Paginated;
                    let expected_base = position
                        .checked_sub(1)
                        .and_then(|index| scan_segments[index].2);
                    if paginated != expected_paginated
                        || paginated && meta.meta.history_base != expected_base
                    {
                        return Err(io::Error::other("rollout ancestry changed during scan"));
                    }
                    // A fork can supply model context without granting access to the
                    // source thread's discarded windows. A same-owner revert is not a fork.
                    if meta.meta.id != thread_id {
                        if cutoff.is_none() {
                            return Err(io::Error::other("history leaf belongs to another thread"));
                        }
                        if let RolloutForwardReader::Compressed(mut decoder) =
                            reader.into_inner().source.into_inner()
                        {
                            io::copy(&mut decoder, &mut io::sink())?;
                        }
                        continue;
                    }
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
                    let next = first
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
                    (paginated, next, meta.meta.subagent_history_start_ordinal)
                };
                loop {
                    if stop.is_closed() {
                        return Err(io::Error::other("scan cancelled"));
                    }
                    if compressed_to_eof {
                        if !read_complete_rollout_record(&mut reader, &mut bytes)? {
                            break;
                        }
                    } else {
                        bytes.clear();
                        if reader.read_until(b'\n', &mut bytes)? == 0 {
                            break;
                        }
                    }
                    let line = parse_record(&bytes)?;
                    if paginated && line.ordinal != Some(next) {
                        return Err(io::Error::other("noncontiguous rollout history"));
                    }
                    let ordinal = next;
                    next = next
                        .checked_add(1)
                        .ok_or_else(|| io::Error::other("history ordinal overflow"))?;
                    if start.is_some_and(|start| ordinal < start) {
                        continue;
                    }
                    match line.item {
                        RolloutItem::Compacted(checkpoint) => {
                            let id = checkpoint
                                .window_id
                                .as_ref()
                                .and_then(codex_protocol::ContextWindowId::validated)
                                .map_or_else(
                                    || format!("local:{rollout_id}:{ordinal}"),
                                    |id| id.to_string(),
                                );
                            if active_window.as_ref() != Some(&id) {
                                if paginated
                                    && let Some(previous) = checkpoint
                                        .previous_window_id
                                        .as_ref()
                                        .and_then(codex_protocol::ContextWindowId::validated)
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
                        RolloutItem::ResponseItem(item) => {
                            seen = true;
                            visit(
                                &mut output,
                                MementoHistoryRecord::Item {
                                    rollout_id: *rollout_id,
                                    ordinal,
                                    item,
                                },
                            )
                        }
                        _ => {}
                    }
                }
                if let Some(cutoff) = cutoff
                    && (reader.get_ref().source.limit() != 0
                        || next != cutoff.end_ordinal_exclusive)
                {
                    return Err(io::Error::other("history ended before its cutoff"));
                }
                // Cutoffs bound ownership, not frame integrity. Check the compressed
                // suffix without parsing, exposing or materializing its records.
                if cutoff.is_some()
                    && let RolloutForwardReader::Compressed(decoder) =
                        reader.get_mut().source.get_mut()
                {
                    io::copy(decoder, &mut io::sink())?;
                }
                if cutoff.is_none() && start.is_some_and(|start| next < start) {
                    return Err(io::Error::other("history ended before the child boundary"));
                }
                if cutoff.is_none()
                    && let (Some(revision), Some(window), Some(ancestors)) =
                        (&revision, &active_window, &revisions)
                {
                    if hash_plain && reader.get_ref().source.limit() != 0 {
                        return Err(io::Error::other("rollout shortened during scan"));
                    }
                    checkpoint = Some(MementoCheckpoint {
                        thread: thread_id,
                        rollout: *rollout_id,
                        ancestors: Arc::clone(ancestors),
                        revision: Some(revision.clone()),
                        next,
                        window: window.clone(),
                        seen,
                        paginated,
                        plain: reader
                            .get_ref()
                            .prefix
                            .as_ref()
                            .map(|prefix| (end, prefix.digest())),
                    });
                }
            }
            Ok((output, checkpoint))
        })
        .await;
        drop(keep_running);
        let (output, mut checkpoint) = result
            .map_err(|_| history_error(io::Error::other("scan worker failed")))?
            .map_err(history_error)?;
        if let Some(candidate) = &mut checkpoint {
            if ancestor_revisions(ancestors).await.as_deref() != Some(candidate.ancestors.as_ref())
            {
                // A parent can append past its child's immutable cutoff while
                // reading. Keep the validated snapshot but do not republish it.
                return Ok((output, None));
            }
            if super::history_revision::read(leaf).await != candidate.revision {
                // A tool's usage record can land during the scan. A plain snapshot
                // still has a digest: require byte verification on its next use.
                if candidate.plain.is_none() {
                    return Ok((output, None));
                }
                candidate.revision = None;
            }
            let coordination = self.live_writer_locks.coordination(thread_id).await;
            *coordination.memento.lock().await = checkpoint.clone();
        }
        Ok((output, checkpoint))
    }
}

// Hash complete, bounded rollout bytes before splitting them into JSONL records.
// A failed parse never publishes the fingerprint, even if the buffer read ahead.
struct FingerprintedRead<R> {
    source: R,
    prefix: Option<RolloutPrefix>,
}

impl<R: Read> Read for FingerprintedRead<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let count = self.source.read(buffer)?;
        if let Some(prefix) = &mut self.prefix {
            prefix.update(&buffer[..count]);
        }
        Ok(count)
    }
}

async fn ancestor_revisions(segments: &[Segment]) -> Option<Vec<AncestorRevision>> {
    if segments.len() > MAX_CACHED_ANCESTORS {
        return None;
    }
    let mut revisions = Vec::with_capacity(segments.len());
    for (rollout, path, cutoff) in segments {
        revisions.push(AncestorRevision {
            rollout: *rollout,
            cutoff: (*cutoff)?,
            revision: super::history_revision::read(path).await?,
        });
    }
    Some(revisions)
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
