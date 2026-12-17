use std::collections::HashMap;
use std::collections::HashSet;

use codex_protocol::ThreadId;
use futures::TryStreamExt;
use sqlx::QueryBuilder;
use sqlx::Sqlite;

use super::super::LocalThreadStore;
use super::super::rollout_lineage::LineageWalk;
use super::super::rollout_lineage::RolloutLineageSegment;
use super::read::stored_thread_item_row;
use super::read::validate_thread_for_paginated_reads;
use super::sqlite_integer;
use super::thread_history_error;
use crate::StoredThreadItem;
use crate::ThreadStoreResult;

const TURN_ID_BATCH_SIZE: usize = 100;

#[tracing::instrument(level = "trace", skip(store, turn_ids), fields(turn_count = turn_ids.len()))]
pub(in crate::local) async fn list_full_items_for_turns(
    store: &LocalThreadStore,
    thread_id: ThreadId,
    turn_ids: &[String],
    include_archived: bool,
) -> ThreadStoreResult<HashMap<String, Vec<StoredThreadItem>>> {
    validate_thread_for_paginated_reads(store, thread_id, include_archived, "list_items").await?;
    let mut seen = HashSet::new();
    let distinct_turn_ids: Vec<&str> = turn_ids
        .iter()
        .map(String::as_str)
        .filter(|&id| seen.insert(id))
        .collect();
    if distinct_turn_ids.is_empty() {
        return Ok(HashMap::new());
    }

    let pool = store.thread_history_db().await?;
    let mut lineage = LineageWalk::for_history_page(store, thread_id);
    let segments = lineage.resolve_all().await?;

    let mut unresolved = distinct_turn_ids.clone();
    let mut max_depth: HashMap<&str, Option<usize>> = HashMap::new();
    for (depth, segment) in segments.iter().enumerate() {
        if unresolved.is_empty() {
            break;
        }
        let mut matched_depths = HashMap::new();
        for chunk in unresolved.chunks(TURN_ID_BATCH_SIZE) {
            let mut query = QueryBuilder::<Sqlite>::new(
                "SELECT turn_id, rollout_ordinal, rollout_end_ordinal \
                 FROM thread_turns INDEXED BY sqlite_autoindex_thread_turns_1",
            );
            push_segment_turn_filter(&mut query, segment, chunk)?;
            let rows = query
                .build_query_as::<(String, i64, Option<i64>)>()
                .fetch_all(pool)
                .await
                .map_err(thread_history_error)?;
            for (turn_id, rollout_ordinal, rollout_end_ordinal) in rows {
                let cap = (rollout_end_ordinal != Some(rollout_ordinal)).then_some(depth);
                matched_depths.insert(turn_id, cap);
            }
        }
        // Only the newest match decides whether to inherit items. A synthetic fork-boundary
        // row stays uncapped even if an older segment has the real turn start.
        unresolved.retain(|&id| {
            let Some(cap) = matched_depths.remove(id) else {
                return true;
            };
            max_depth.insert(id, cap);
            false
        });
    }

    let mut selected = Vec::new();
    for (depth, segment) in segments.iter().enumerate().rev() {
        let eligible: Vec<&str> = distinct_turn_ids
            .iter()
            .copied()
            .filter(|id| {
                max_depth
                    .get(id)
                    .copied()
                    .flatten()
                    .is_none_or(|cap| depth <= cap)
            })
            .collect();
        for chunk in eligible.chunks(TURN_ID_BATCH_SIZE) {
            let mut query = QueryBuilder::<Sqlite>::new(
                "SELECT turn_id, item_id, rollout_ordinal, updated_at_ordinal, \
                        created_at_ms, started_at_ms, completed_at_ms, item_json \
                 FROM thread_items INDEXED BY idx_thread_items_by_turn_page",
            );
            push_segment_turn_filter(&mut query, segment, chunk)?;
            query.push(" ORDER BY turn_id ASC, rollout_ordinal ASC");
            let mut rows = query.build().fetch(pool);
            while let Some(row) = rows.try_next().await.map_err(thread_history_error)? {
                selected.push(stored_thread_item_row(row)?);
            }
        }
    }
    super::images::hydrate_projected_payloads(
        store,
        &lineage.into_resolved_lineage(),
        selected.iter_mut().map(|row| {
            (
                u64::try_from(row.position.rollout_ordinal).ok(),
                &mut row.item.payload,
            )
        }),
        super::ImageHydration::Eager,
    )
    .await?;
    let mut items_by_turn: HashMap<String, Vec<StoredThreadItem>> = HashMap::new();
    for row in selected {
        items_by_turn
            .entry(row.item.turn_id.clone())
            .or_default()
            .push(row.item);
    }
    Ok(items_by_turn)
}

fn push_segment_turn_filter(
    query: &mut QueryBuilder<Sqlite>,
    segment: &RolloutLineageSegment,
    turn_ids: &[&str],
) -> ThreadStoreResult<()> {
    query
        .push(" WHERE thread_id = ")
        .push_bind(segment.rollout_id().to_string())
        .push(" AND turn_id IN (");
    let mut ids = query.separated(", ");
    for &id in turn_ids {
        ids.push_bind(id);
    }
    ids.push_unseparated(")");
    query
        .push(" AND rollout_ordinal >= ")
        .push_bind(sqlite_integer(segment.start_ordinal(), "rollout ordinal")?);
    if let Some(end_ordinal) = segment.end_ordinal() {
        query
            .push(" AND rollout_ordinal < ")
            .push_bind(sqlite_integer(end_ordinal, "rollout ordinal")?);
    }
    Ok(())
}
