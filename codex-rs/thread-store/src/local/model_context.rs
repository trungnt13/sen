//! Reconstructs model context and preserves source runtime metadata across fork cutoffs.

use std::io;
use std::path::Path;

use codex_protocol::ThreadId;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::HistoryPosition;
use codex_protocol::protocol::ThreadHistoryMode;
use codex_rollout::ContextCounts;
use codex_rollout::ModelContextScan;
use codex_rollout::ModelContextScanProgress;
use codex_rollout::ReverseJsonlScanner;
use codex_rollout::RolloutItem;
use codex_rollout::RolloutLine;
use codex_rollout::ScanOutcome;

use super::LocalThreadStore;
use super::read_thread;
use super::read_thread::read_required_session_meta_line;
use super::rollout_image_hydration;
use super::rollout_lineage::RolloutLineage;
use super::thread_rollout_resolver;
use crate::LoadThreadHistoryParams;
use crate::StoredModelContext;
use crate::ThreadStoreError;
use crate::ThreadStoreResult;

#[cfg(test)]
#[path = "model_context_tests.rs"]
mod tests;

/// Loads rollout items needed to reconstruct the latest model-visible context.
///
/// Paginated JSONL rollouts use a reverse scan. It stops at the newest `CompactedItem` with both
/// replacement history and a window number, and returns that compaction plus its newer suffix. If
/// the newest compaction lacks either field, the scan continues to the beginning of the rollout.
///
/// Compressed segments are decoded before applying their original JSONL offsets. Legacy rollouts
/// keep the existing full-history path.
pub(super) async fn load_latest_model_context(
    store: &LocalThreadStore,
    params: LoadThreadHistoryParams,
) -> ThreadStoreResult<StoredModelContext> {
    let resolved = if params.include_archived {
        thread_rollout_resolver::resolve_current_including_archived(store, params.thread_id).await?
    } else {
        thread_rollout_resolver::resolve_current(store, params.thread_id).await?
    };
    let path =
        resolved
            .map(|resolved| resolved.path)
            .ok_or_else(|| ThreadStoreError::InvalidRequest {
                message: format!("no rollout found for thread id {}", params.thread_id),
            })?;

    load_from_rollout_path(store, params.thread_id, &path).await
}

pub(super) async fn load_from_rollout_path(
    store: &LocalThreadStore,
    thread_id: ThreadId,
    path: &Path,
) -> ThreadStoreResult<StoredModelContext> {
    let before = super::history_revision::read(path).await;
    let session_meta = read_required_session_meta_line(path).await?;
    if session_meta.meta.id != thread_id {
        return Err(ThreadStoreError::InvalidRequest {
            message: format!(
                "rollout at {} belongs to thread {}, not {}",
                path.display(),
                session_meta.meta.id,
                thread_id
            ),
        });
    }

    let items = if matches!(session_meta.meta.history_mode, ThreadHistoryMode::Paginated) {
        let lineage = store
            .resolve_rollout_lineage(thread_id, Some(path.to_path_buf()))
            .await?;
        let mut items = lineage
            .read_with_fallback(store, |lineage| {
                scan_model_context_from_lineage(
                    store.config.codex_home.as_path(),
                    lineage,
                    Some(thread_id),
                )
            })
            .await?;
        items.insert(0, RolloutItem::SessionMeta(Box::new(session_meta)));
        items
    } else {
        read_thread::load_history_items(path).await?
    };

    let after = super::history_revision::read(path).await;
    Ok(StoredModelContext {
        revision: before.filter(|revision| Some(revision) == after.as_ref()),
        thread_id,
        items,
    })
}

/// Recover settings from the latest context without resolving images past the fork cutoff.
pub(super) async fn load_latest_fork_settings(
    store: &LocalThreadStore,
    thread_id: ThreadId,
) -> ThreadStoreResult<Vec<RolloutItem>> {
    let lineage = store
        .resolve_rollout_lineage(thread_id, /*initial_path*/ None)
        .await?;
    let mut meta = read_required_session_meta_line(&lineage.fork_source()?.rollout_path).await?;
    let (mut items, _) = lineage
        .read_with_fallback(store, |lineage| {
            scan_stored_context(lineage, /*resume_owner*/ None)
        })
        .await?;
    // A compaction can carry the version even when there is no later TurnContext.
    meta.meta.multi_agent_version = meta.meta.multi_agent_version.or_else(|| {
        items
            .iter()
            .rev()
            .find_map(codex_rollout::resume_multi_agent_version)
    });
    items.retain(|item| {
        matches!(
            item,
            RolloutItem::TurnContext(_)
                | RolloutItem::EventMsg {
                    event: EventMsg::ThreadSettingsApplied(_),
                    ..
                }
        )
    });
    items.insert(0, RolloutItem::SessionMeta(Box::new(meta)));
    Ok(items)
}

/// Recover the allocation cursor from stored IDs without restoring the prepared images again.
pub(super) async fn next_fork_item_ordinal(
    lineage: RolloutLineage,
    base: HistoryPosition,
) -> ThreadStoreResult<u64> {
    let (items, _) =
        scan_stored_context(lineage.truncate_at(base).await?, /*resume_owner*/ None).await?;
    Ok(codex_rollout::next_model_id_ordinals(&items).0)
}

/// Stop at the retained prefix rather than loading either side of the revert into memory.
pub(super) async fn reverts_provider_window(
    lineage: RolloutLineage,
    history_base: Option<HistoryPosition>,
) -> ThreadStoreResult<bool> {
    let (crosses_window, _) = scan_lineage(
        lineage,
        /*resume_owner*/ None,
        /*state*/ false,
        move |crosses_window, line| {
            if history_base.is_some_and(|base| {
                line.ordinal
                    .is_some_and(|ordinal| ordinal < base.end_ordinal_exclusive)
            }) {
                return true;
            }
            *crosses_window = line
                .item
                .provider_window_settings()
                .is_some_and(|settings| settings.starts_provider_window);
            *crosses_window
        },
    )
    .await?;
    Ok(crosses_window)
}

/// Loads startup context from a fork's frozen inherited prefix.
/// Each inherited image is read under the ownership of its source rollout.
pub(super) async fn load_for_fork(
    codex_home: &Path,
    lineage: RolloutLineage,
    history_base: Option<HistoryPosition>,
) -> ThreadStoreResult<Vec<RolloutItem>> {
    let mut session_meta =
        read_required_session_meta_line(&lineage.fork_source()?.rollout_path).await?;
    if session_meta.meta.multi_agent_version.is_none() {
        // Recover only the runtime version before applying the fork cutoff. Stop at the
        // newest version-bearing context instead of retaining the source's full replay.
        let (version, _) = scan_lineage(
            lineage.clone(),
            /*resume_owner*/ None,
            /*state*/ None,
            |version, line| {
                *version = codex_rollout::resume_multi_agent_version(&line.item);
                version.is_some()
            },
        )
        .await?;
        session_meta.meta.multi_agent_version = version;
    }
    let mut items = match history_base {
        Some(history_base) => {
            let prefix = lineage.clone().truncate_at(history_base).await?;
            // A revert can create multiple physical rollouts for one logical chat.
            // Only a cutoff in another chat needs the inherited-route guard.
            if history_base.thread_id != lineage.fork_source()?.rollout_id
                && read_required_session_meta_line(&prefix.fork_source()?.rollout_path)
                    .await?
                    .meta
                    .id
                    != session_meta.meta.id
                && reverts_provider_window(lineage, Some(history_base)).await?
            {
                return Err(ThreadStoreError::InvalidRequest {
                    message: "Fork from the original chat before its provider change".to_owned(),
                });
            }
            scan_model_context_from_lineage(codex_home, prefix, /*resume_owner*/ None).await?
        }
        None => Vec::new(),
    };
    items.insert(0, RolloutItem::SessionMeta(Box::new(session_meta)));
    Ok(items)
}

/// Scan a fork lineage and hydrate each item using its source rollout's ownership.
async fn scan_model_context_from_lineage(
    codex_home: &Path,
    lineage: RolloutLineage,
    resume_owner: Option<ThreadId>,
) -> ThreadStoreResult<Vec<RolloutItem>> {
    let reads = lineage.reads.clone();
    let (mut items, segments) = scan_stored_context(lineage, resume_owner).await?;
    let mut remaining = items.as_mut_slice();
    for (path, count) in segments.into_iter().rev() {
        let (batch, rest) = remaining.split_at_mut(count);
        rollout_image_hydration::hydrate_history_images(codex_home, &path, batch, &reads).await?;
        remaining = rest;
    }
    Ok(items)
}

/// Physical rollout paths and item counts in reverse scan order.
type ScannedSegments = Vec<(std::path::PathBuf, usize)>;

async fn scan_stored_context(
    lineage: RolloutLineage,
    resume_owner: Option<ThreadId>,
) -> ThreadStoreResult<(Vec<RolloutItem>, ScannedSegments)> {
    let (scan, segments) = scan_lineage(
        lineage,
        resume_owner,
        ModelContextScan::default(),
        |scan, line| scan.push(line.item) == ModelContextScanProgress::Complete,
    )
    .await?;
    Ok((scan.finish(), segments))
}

/// Visit local deltas newest first, stopping at the requested version or context boundary.
/// Each scan honors the same frozen offsets and cancellation signal.
async fn scan_lineage<T: Send + 'static>(
    lineage: RolloutLineage,
    mut resume_owner: Option<ThreadId>,
    mut state: T,
    mut visit: impl FnMut(&mut T, RolloutLine) -> bool + Send + 'static,
) -> ThreadStoreResult<(T, ScannedSegments)> {
    let (stop, keep_running) = tokio::sync::oneshot::channel::<()>();
    let scan = tokio::task::spawn_blocking(move || {
        let mut segments = Vec::new();
        'segments: for segment in lineage.segments.into_iter().rev() {
            let (path, count) = segments.push_mut((segment.rollout_path, 0));
            let file = lineage.reads.open(path, || stop.is_closed())?;
            let mut scanner = match segment.end {
                Some(end) => ReverseJsonlScanner::new_at(file, end.end_byte_offset)?,
                None => ReverseJsonlScanner::new(file)?,
            };
            while let Some(outcome) = scanner.scan_next_model_context_line()? {
                let ScanOutcome::Parsed(mut line) = outcome else {
                    continue;
                };
                if matches!(line.item, RolloutItem::SessionMeta(_)) {
                    break;
                }
                // Stock checkpoints replace the model window but omit SEN totals.
                // Continue only the existing reader, never replay the older items.
                if let RolloutItem::Compacted(checkpoint) = &mut line.item
                    && let Some(owner) = resume_owner.take()
                    && checkpoint.replacement_history.is_some()
                    && checkpoint.window_number.is_some()
                    && let Some(meta) = &mut checkpoint.resume_metadata
                    && meta.context_counts.is_none()
                    && meta
                        .dynamic_tools
                        .as_ref()
                        .is_some_and(|tools| tools.thread_id == owner)
                {
                    meta.context_counts = prior_counts(&mut scanner, owner, || stop.is_closed());
                }
                *count += 1;
                if visit(&mut state, line) {
                    break 'segments;
                }
            }
        }
        Ok::<_, io::Error>((state, segments))
    })
    .await
    .map_err(|err| ThreadStoreError::Internal {
        message: format!("failed to join model context scan: {err}"),
    })?;
    drop(keep_running);
    scan.map_err(|err| ThreadStoreError::Internal {
        message: format!("failed to scan paginated model context lineage: {err}"),
    })
}

/// Stock never carries SEN totals forward. Use only confirmed activity on this
/// segment, stopping at the first saved baseline. A gap must not fail resume.
fn prior_counts(
    scanner: &mut ReverseJsonlScanner<impl io::Read + io::Seek>,
    owner: ThreadId,
    cancelled: impl Fn() -> bool,
) -> Option<(ThreadId, ContextCounts)> {
    scanner.limit_lookback(8 * 1024 * 1024);
    let mut delta = ContextCounts::default();
    while !cancelled() && !delta.incomplete {
        let ScanOutcome::Parsed(line) = scanner.scan_next_model_context_line().ok()?? else {
            return None;
        };
        match &line.item {
            RolloutItem::Compacted(item) => {
                let Some((id, mut totals)) = item.resume_metadata.as_ref()?.context_counts else {
                    continue;
                };
                if id != owner || totals.incomplete {
                    return None;
                }
                totals.note_writes += delta.note_writes;
                totals.note_reads += delta.note_reads;
                totals.ambiguous |= delta.ambiguous;
                totals.legacy = true;
                return Some((owner, totals));
            }
            RolloutItem::SessionMeta(header) => {
                delta.legacy = true;
                return (header.meta.id == owner
                    && header.meta.history_base.is_none()
                    && header.meta.forked_from_id.is_none()
                    && delta.has_activity())
                .then_some((owner, delta));
            }
            _ => delta.restore(owner, &line.item),
        }
    }
    None
}
