use std::sync::Arc;

use crate::session::note_status::ReadNoteFirst;
use crate::session::note_status::SaveRequests;
use crate::session::note_status::SavingNote;
use crate::session::session::Session;
use crate::session::step_context::StepContext;
use codex_history::ContextTransitionActor;
use codex_protocol::error::Result as CodexResult;

/// Install a durable Memento window without summarizing the old window.
pub(crate) async fn run_context_reset(
    sess: &Arc<Session>,
    step_context: &StepContext,
    actor: ContextTransitionActor,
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
    sess.start_new_context_window(step_context, world_state, actor)
        .await?;
    turn_context.extension_data.remove::<SavingNote>();
    turn_context.extension_data.remove::<SaveRequests>();
    turn_context.extension_data.remove::<ReadNoteFirst>();
    Ok(true)
}
