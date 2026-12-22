use std::sync::Arc;

use crate::session::session::Session;
use crate::session::step_context::StepContext;
use codex_protocol::error::Result as CodexResult;
use codex_protocol::items::ContextCompactionItem;
use codex_protocol::items::TurnItem;

/// Honor an explicit `new_context` request without summarizing the old window.
pub(crate) async fn run_context_reset(
    sess: &Arc<Session>,
    step_context: &StepContext,
) -> CodexResult<bool> {
    let turn_context = &step_context.turn;
    if !sess.inline_compaction_allowed(turn_context)? {
        return Ok(false);
    }
    let world_state = Arc::new(
        sess.build_world_state_for_step(step_context, /*new_window*/ true)
            .await?,
    );
    if !sess.inline_compaction_allowed(turn_context)? {
        return Ok(false);
    }
    let _profile_guard = turn_context.turn_timing_state.begin_compaction();
    let compaction_item = TurnItem::ContextCompaction(ContextCompactionItem::memento_reset());
    sess.emit_turn_item_started(turn_context, &compaction_item)
        .await;
    // This reset installs history without making a remote compaction request.
    let trace = sess.services.rollout_thread_trace.compaction_trace_context(
        &turn_context.sub_id,
        compaction_item.id(),
        &turn_context.model_info().slug,
        &turn_context.provider.info().name,
    );
    sess.start_new_context_window(step_context, world_state, &trace)
        .await?;
    sess.emit_turn_item_completed(
        turn_context,
        compaction_item.with_installed_transition(codex_history::ContextTransition::MEMENTO_RESET),
    )
    .await;

    Ok(true)
}
