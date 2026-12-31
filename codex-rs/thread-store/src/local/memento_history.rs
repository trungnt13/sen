//! Scans owned original records without loading model replay or the transcript projection.

use std::io;
use std::io::BufRead;
use std::io::BufReader;
use std::io::Read;
use std::io::Seek;
use std::sync::Arc;

use codex_protocol::ThreadId;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::HistoryPosition;
use codex_protocol::protocol::ThreadHistoryMode;
use codex_rollout::ResponseItemEnvelope;
use codex_rollout::RolloutForwardReader;
use codex_rollout::RolloutImageDb;
use codex_rollout::RolloutImageOwner;
use codex_rollout::RolloutItem;
use codex_rollout::RolloutLine;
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

// A HistoryPosition already names the immutable rollout and both cutoffs.
type AncestorRevision = (HistoryPosition, String);

/// Proof of a successful scan of the selected rollout and its ancestors. No recovered content is stored here.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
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
    /// Required so indexes saved without it are rebuilt.
    may_name_source_window: bool,
}

/// Recovery can reuse a validated index. Inspection reads the original evidence
/// without flushing the writer or changing the recovery index.
pub enum MementoScan {
    Recovery(Option<MementoCheckpoint>),
    Inspect,
}

/// One record in the thread's own recoverable context history.
pub enum MementoHistoryRecord<'a> {
    Original(&'a RolloutLine),
    /// The caller can replay its index for the supplied checkpoint before visiting the tail.
    Resume,
    /// This source cannot produce a reusable checkpoint. Stream without indexing.
    Uncached,
    Window(String),
    Item {
        /// Position immediately before this owned record.
        position: HistoryPosition,
        item: ResponseItemEnvelope,
    },
}

impl LocalThreadStore {
    /// Opens the image store for a record from an authorized Memento scan.
    pub async fn memento_image_source(
        &self,
        thread: ThreadId,
        rollout: ThreadId,
    ) -> Option<(RolloutImageDb, RolloutImageOwner)> {
        let leaf = thread_rollout_resolver::resolve_current_including_archived(self, thread)
            .await
            .ok()??;
        let path = if leaf.rollout_id == rollout {
            leaf.path
        } else {
            self.resolve_rollout_lineage(thread, Some(leaf.path))
                .await
                .ok()?
                .segments
                .into_iter()
                .find(|segment| segment.rollout_id == rollout)?
                .rollout_path
        };
        let (path, home) = codex_rollout::rollout_image_home(&self.config.codex_home, &path)
            .await
            .ok()?;
        let owner = codex_rollout::rollout_image_owner(&path).await.ok()?;
        if owner.thread_id != thread {
            return None;
        }
        Some((RolloutImageDb::open_read_only(&home).await.ok()?, owner))
    }

    /// Validate the complete history before allowing reset, including any newly written tail.
    #[tracing::instrument(level = "trace", skip_all)]
    pub async fn memento_history_readable(&self, thread_id: ThreadId) -> ThreadStoreResult<bool> {
        let coordination = self.live_writer_locks.coordination(thread_id).await;
        let checkpoint = coordination.memento.lock().await.clone();
        let seen_before = checkpoint.as_ref().is_some_and(|prior| prior.seen);
        let (seen, _) = self
            .scan_memento_history(
                thread_id,
                MementoScan::Recovery(checkpoint),
                /*output*/ false,
                move |seen, record| match record {
                    MementoHistoryRecord::Resume => *seen = seen_before,
                    MementoHistoryRecord::Window(_)
                    | MementoHistoryRecord::Uncached
                    | MementoHistoryRecord::Original(_) => {}
                    MementoHistoryRecord::Item { .. } => *seen = true,
                },
            )
            .await?;
        Ok(seen)
    }

    /// Rehydrate a bounded suffix of a previously scanned leaf. The caller must
    /// authorize the thread and use these candidates only on a validated Resume.
    #[tracing::instrument(level = "trace", skip_all)]
    pub async fn read_memento_tail(
        &self,
        thread: ThreadId,
        checkpoint: &MementoCheckpoint,
        start: HistoryPosition,
    ) -> Option<Vec<(u64, ResponseItemEnvelope)>> {
        let next = checkpoint.next;
        if checkpoint.thread != thread
            || !checkpoint.paginated
            || start.thread_id != checkpoint.rollout
            || next.checked_sub(start.end_ordinal_exclusive)? > 512
        {
            return None;
        }
        let leaf =
            thread_rollout_resolver::resolve_current_including_archived(self, checkpoint.thread)
                .await
                .ok()??;
        let revision = super::history_revision::read(&leaf.path).await?;
        let unchanged = checkpoint.revision.as_ref() == Some(&revision);
        let plain = checkpoint.plain;
        if leaf.rollout_id != start.thread_id {
            return None;
        }
        let path = leaf.path.clone();
        let (stop, keep_running) = tokio::sync::oneshot::channel::<()>();
        let rows = tokio::task::spawn_blocking(move || {
            let mut reader = open_rollout_forward_reader(&path, || stop.is_closed()).ok()?;
            let offset = start.end_byte_offset;
            const MAX_TAIL: u64 = 512 * 1024;
            let limit = match &mut reader {
                RolloutForwardReader::Plain(file) => {
                    let (end, digest) = plain?;
                    let length = end.checked_sub(offset)?;
                    // Validate on this descriptor before decoding. The normal scan
                    // independently verifies the prefix before accepting appends.
                    if length > MAX_TAIL
                        || !unchanged
                            && !RolloutPrefix::default().resume(file, end, &digest).ok()?
                    {
                        return None;
                    }
                    file.seek(io::SeekFrom::Start(offset)).ok()?;
                    length
                }
                RolloutForwardReader::Compressed(decoder) => {
                    if !unchanged || plain.is_some() {
                        return None;
                    }
                    // Single-frame archives must inflate the prefix, but need
                    // neither its JSON objects nor a temporary decoded file.
                    if io::copy(&mut decoder.take(offset), &mut io::sink()).ok()? != offset {
                        return None;
                    }
                    MAX_TAIL
                }
            };
            let mut reader = BufReader::new(reader.take(limit));
            let mut bytes = Vec::new();
            let mut rows = Vec::new();
            for ordinal in start.end_ordinal_exclusive..next {
                let line =
                    read_record(&mut reader, &mut bytes, /*compressed_to_eof*/ false).ok()??;
                if line.ordinal != Some(ordinal) {
                    return None;
                }
                match line.item {
                    RolloutItem::ResponseItem(item) => rows.push((ordinal, item)),
                    RolloutItem::Compacted(_) | RolloutItem::SessionMeta(_) => return None,
                    _ => {}
                }
            }
            // Reach the prior plain boundary or the end of the compressed stream.
            // Only a plain file is expected to consume the exact byte limit.
            if !reader.fill_buf().ok()?.is_empty()
                || (reader.get_ref().limit() == 0) != plain.is_some()
            {
                return None;
            }
            Some(rows)
        })
        .await
        .ok()??;
        drop(keep_running);
        (super::history_revision::read(&leaf.path).await == Some(revision)).then_some(rows)
    }

    /// Visits persisted context history in order, without retaining its payloads.
    /// The caller must authorize the target thread before scanning.
    #[tracing::instrument(level = "trace", skip_all)]
    pub async fn scan_memento_history<T: Send + 'static>(
        &self,
        thread_id: ThreadId,
        scan: MementoScan,
        mut output: T,
        mut visit: impl FnMut(&mut T, MementoHistoryRecord<'_>) + Send + 'static,
    ) -> ThreadStoreResult<(T, Option<MementoCheckpoint>)> {
        let writer = async || {
            self.live_recorders
                .lock()
                .await
                .get(&thread_id)
                .map(|entry| Arc::downgrade(&entry.writer_lock))
                .ok_or(ThreadStoreError::ThreadNotFound { thread_id })
        };
        let (previous, initial) = match scan {
            MementoScan::Recovery(previous) => (previous, None),
            MementoScan::Inspect => (None, Some(writer().await?)),
        };
        let inspect = initial.is_some();
        let resolved = {
            let _guard = self.live_writer_locks.lock(thread_id).await;
            if !inspect
                && let Ok((recorder, _, _)) = live_writer::live_writer_parts(self, thread_id).await
            {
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
        let leaf_rollout = resolved.rollout_id;
        let leaf = resolved.path;
        let ancestors = if expected_paginated && meta.history_base.is_some() {
            let mut lineage = self
                .resolve_rollout_lineage(thread_id, Some(leaf.clone()))
                .await?;
            // The final segment is the selected leaf, which has no cutoff.
            lineage.segments.pop();
            lineage.segments
        } else {
            Vec::new()
        };
        let ancestors = Arc::new(ancestors);
        let revisions: Option<Arc<[AncestorRevision]>> = if inspect {
            None // Display neither reads nor populates the recovery index.
        } else {
            ancestor_revisions(&ancestors).await.map(Arc::from)
        };
        let revision = if revisions.is_some() {
            super::history_revision::read(&leaf).await
        } else {
            None
        };
        let scan_ancestors = Arc::clone(&ancestors);
        let scan_leaf = leaf.clone();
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
            let mut source = open_rollout_forward_reader(&scan_leaf, cancelled)?;
            let mut prefix = None;
            let mut offset = 0;
            let leaf_end = match &mut source {
                RolloutForwardReader::Plain(file) => {
                    let end = complete_end(file)?;
                    file.rewind()?;
                    if revision.is_some() {
                        let fingerprint = prefix.insert(RolloutPrefix::default());
                        if let Some((length, digest)) = prior.and_then(|old| old.plain)
                            && length <= end
                            && fingerprint.resume(file, length, &digest)?
                        {
                            offset = length;
                        }
                    }
                    end
                }
                RolloutForwardReader::Compressed(_) => u64::MAX,
            };
            let resume = prior.filter(|_| offset != 0);
            let ancestors = scan_ancestors
                .iter()
                .filter(|_| resume.is_none())
                .map(|segment| {
                    let cutoff = segment
                        .end
                        .ok_or_else(|| io::Error::other("missing ancestor cutoff"))?;
                    let reader = open_rollout_forward_reader(&segment.rollout_path, cancelled)?;
                    Ok((segment.rollout_id, reader, Some(cutoff)))
                });
            let leaf = std::iter::once(Ok::<_, io::Error>((leaf_rollout, source, None)));
            let mut active_window = None;
            // Root forks once continued the source's window, so their first checkpoint
            // names it instead of the window in their own header.
            let mut may_name_source_window = false;
            let mut seen = false;
            let mut expected_base = None;
            for segment in ancestors.chain(leaf) {
                let (rollout_id, source, cutoff) = segment?;
                let (length, fingerprint) = match cutoff {
                    Some(end) => (end.end_byte_offset, None),
                    None => (leaf_end - offset, prefix.take()),
                };
                let compressed_to_eof =
                    cutoff.is_none() && matches!(&source, RolloutForwardReader::Compressed(_));
                let mut reader = BufReader::with_capacity(
                    /*capacity*/ 64 * 1024,
                    FingerprintedRead {
                        source: source.take(length),
                        prefix: fingerprint,
                    },
                );
                let mut bytes = Vec::new();
                let mut awaiting_owner = false;
                let (paginated, mut next, start) = if let Some(old) = resume {
                    active_window = Some(old.window.clone());
                    seen = old.seen;
                    may_name_source_window = old.may_name_source_window;
                    visit(&mut output, MementoHistoryRecord::Resume);
                    // The previous scan reached the child's owned boundary.
                    (old.paginated, old.next, None)
                } else {
                    let line = read_record(&mut reader, &mut bytes, compressed_to_eof)?
                        .ok_or_else(|| {
                            io::Error::other("original history has no complete record")
                        })?;
                    let RolloutItem::SessionMeta(meta) = line.item else {
                        return Err(io::Error::other("missing session header"));
                    };
                    let paginated = meta.meta.history_mode == ThreadHistoryMode::Paginated;
                    if paginated != expected_paginated
                        || paginated && meta.meta.history_base != expected_base
                    {
                        return Err(io::Error::other("rollout ancestry changed during scan"));
                    }
                    expected_base = cutoff;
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
                        // Portable handoffs start with destination-owned settings and
                        // carry only marked reference text. For older copied forks skip
                        // the entire prefix until a host record proves ownership.
                        if !inspect {
                            return Err(io::Error::other("fork has no owned history boundary"));
                        }
                        awaiting_owner = true;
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
                        // A referenced fork can continue its parent's active window even
                        // though its own header allocates a fresh ID. Name the owned
                        // prefix locally for display, not as a recovery window.
                        let inherited_window = inspect
                            && meta.meta.forked_from_id.is_some()
                            && meta.meta.history_base.is_some();
                        let id = meta
                            .meta
                            .context_window
                            .as_ref()
                            .filter(|_| !inherited_window)
                            .and_then(|window| window.window_id.validated())
                            .map_or_else(
                                || format!("local:{rollout_id}:initial"),
                                |id| id.to_string(),
                            );
                        active_window = Some(id.clone());
                        may_name_source_window = meta.meta.forked_from_id.is_some();
                        visit(&mut output, MementoHistoryRecord::Window(id));
                    }
                    (paginated, next, meta.meta.subagent_history_start_ordinal)
                };
                // Count consumed JSONL bytes, not the decoder's read-ahead.
                let mut end_byte_offset = offset + bytes.len() as u64;
                loop {
                    if stop.is_closed() {
                        return Err(io::Error::other("scan cancelled"));
                    }
                    if !read_bytes(&mut reader, &mut bytes, compressed_to_eof)? {
                        break;
                    }
                    let ordinal = next;
                    let record_offset = end_byte_offset;
                    end_byte_offset += bytes.len() as u64;
                    next = next
                        .checked_add(1)
                        .ok_or_else(|| io::Error::other("history ordinal overflow"))?;
                    // Validate ordinals but skip large display-only bodies on explicit reads.
                    if inspect && skip_display_record(&bytes, paginated.then_some(ordinal)) {
                        continue;
                    }
                    let line = decode_record(&bytes)?;
                    if paginated && line.ordinal != Some(ordinal) {
                        return Err(io::Error::other("noncontiguous rollout history"));
                    }
                    if start.is_some_and(|start| ordinal < start) {
                        continue;
                    }
                    if awaiting_owner {
                        if !matches!(line.item.event_msg(), Some(EventMsg::ThreadSettingsApplied(event)) if event.thread_id == Some(thread_id)) {
                            continue;
                        }
                        awaiting_owner = false;
                    }
                    if inspect {
                        visit(&mut output, MementoHistoryRecord::Original(&line));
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
                                    && !std::mem::take(&mut may_name_source_window)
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
                        RolloutItem::ResponseItem(item) if !inspect => {
                            seen = true;
                            visit(
                                &mut output,
                                MementoHistoryRecord::Item {
                                    position: HistoryPosition {
                                        thread_id: rollout_id,
                                        end_ordinal_exclusive: ordinal,
                                        end_byte_offset: record_offset,
                                    },
                                    item,
                                },
                            )
                        }
                        _ => {}
                    }
                }
                if awaiting_owner {
                    return Err(io::Error::other("fork has no confirmed local settings"));
                }
                if let Some(cutoff) = cutoff {
                    if reader.get_ref().source.limit() != 0 || next != cutoff.end_ordinal_exclusive
                    {
                        return Err(io::Error::other("history ended before its cutoff"));
                    }
                    // The cutoff bounds ownership, not compressed frame integrity.
                    if let RolloutForwardReader::Compressed(decoder) =
                        reader.get_mut().source.get_mut()
                    {
                        io::copy(decoder, &mut io::sink())?;
                    }
                    continue;
                }
                if start.is_some_and(|start| next < start) {
                    return Err(io::Error::other("history ended before the child boundary"));
                }
                if !compressed_to_eof && reader.get_ref().source.limit() != 0 {
                    return Err(io::Error::other("rollout shortened during scan"));
                }
                let checkpoint = match (revision, revisions, active_window) {
                    (Some(revision), Some(ancestors), Some(window)) => Some(MementoCheckpoint {
                        thread: thread_id,
                        rollout: leaf_rollout,
                        ancestors,
                        revision: Some(revision),
                        window,
                        next,
                        seen,
                        paginated,
                        plain: reader
                            .get_ref()
                            .prefix
                            .as_ref()
                            .map(|prefix| (leaf_end, prefix.digest())),
                        may_name_source_window,
                    }),
                    _ => None,
                };
                return Ok((output, checkpoint));
            }
            Err(io::Error::other("missing history leaf"))
        })
        .await;
        drop(keep_running);
        let (output, mut checkpoint) = result
            .map_err(|_| history_error(io::Error::other("scan worker failed")))?
            .map_err(history_error)?;
        if let Some(initial) = initial
            && !initial.ptr_eq(&writer().await?)
        {
            return Err(history_error(io::Error::other(
                "writer changed during inspection",
            )));
        }
        if let Some(candidate) = &mut checkpoint {
            if ancestor_revisions(&ancestors).await.as_deref() != Some(candidate.ancestors.as_ref())
            {
                // A parent can append past its child's immutable cutoff while
                // reading. Keep the validated snapshot but do not republish it.
                return Ok((output, None));
            }
            if super::history_revision::read(&leaf).await != candidate.revision {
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

async fn ancestor_revisions(segments: &[RolloutLineageSegment]) -> Option<Vec<AncestorRevision>> {
    if segments.len() > MAX_CACHED_ANCESTORS {
        return None;
    }
    let mut revisions = Vec::with_capacity(segments.len());
    for segment in segments {
        revisions.push((
            segment.end?,
            super::history_revision::read(&segment.rollout_path).await?,
        ));
    }
    Some(revisions)
}

fn read_record(
    reader: &mut impl BufRead,
    bytes: &mut Vec<u8>,
    compressed_to_eof: bool,
) -> io::Result<Option<RolloutLine>> {
    read_bytes(reader, bytes, compressed_to_eof)?
        .then(|| decode_record(bytes))
        .transpose()
}

fn read_bytes(
    reader: &mut impl BufRead,
    bytes: &mut Vec<u8>,
    compressed_to_eof: bool,
) -> io::Result<bool> {
    if compressed_to_eof {
        return read_complete_rollout_record(reader, bytes);
    }
    bytes.clear();
    if reader.read_until(b'\n', bytes)? == 0 {
        return Ok(false);
    }
    if !bytes.ends_with(b"\n") {
        return Err(io::Error::other("incomplete rollout history record"));
    }
    Ok(true)
}

fn decode_record(bytes: &[u8]) -> io::Result<RolloutLine> {
    parse_rollout_line_bytes(bytes).map_err(|_| io::Error::other("invalid rollout history record"))
}

fn skip_display_record(bytes: &[u8], expected: Option<u64>) -> bool {
    #[derive(serde::Deserialize)]
    struct Header<'a> {
        ordinal: Option<u64>,
        r#type: &'a str,
        #[serde(borrow)]
        payload: Payload<'a>,
    }
    #[derive(serde::Deserialize)]
    struct Payload<'a> {
        r#type: &'a str,
        role: Option<&'a str>,
    }
    let Ok(Header {
        ordinal,
        r#type,
        payload,
    }) = serde_json::from_slice(bytes)
    else {
        return false;
    };
    if expected.is_some() && ordinal != expected {
        return false;
    }
    match (r#type, payload.r#type) {
        ("event_msg", "item_completed" | "task_started" | "task_complete" | "token_count") => true,
        ("response_item", "message") => matches!(payload.role, Some("user" | "assistant")),
        (
            "response_item",
            "reasoning" | "agent_message" | "custom_tool_call" | "custom_tool_call_output",
        ) => true,
        _ => false,
    }
}

fn history_error(err: io::Error) -> ThreadStoreError {
    ThreadStoreError::Internal {
        message: format!("cannot read local context history: {err}"),
    }
}
