//! Exercises terminal status across live, interrupted, and replayed turns.
//! Replayed results and work already underway must never appear as new completions.

use super::*;
use crate::terminal_program_status::ProgramStatus;
use pretty_assertions::assert_eq;

#[tokio::test]
async fn program_status_does_not_treat_replayed_results_as_new_or_hide_follow_up_work() {
    let (mut chat, _rx, _op_rx) = make_chatwidget_manual(/*model_override*/ None).await;
    handle_turn_started(&mut chat, "old-turn");
    chat.on_task_complete(
        /*last_agent_message*/ None, /*completion*/ None, /*from_replay*/ true,
    );
    let replayed = chat.desired_program_status();
    handle_turn_started(&mut chat, "live-turn");
    handle_turn_completed(&mut chat, "live-turn", /*duration_ms*/ None);
    let completed = chat.desired_program_status();
    // A queued follow-up is already submitted, before its TurnStarted notification arrives.
    chat.input_queue.user_turn_pending_start = true;
    let pending = chat.desired_program_status();
    assert_eq!(
        [replayed, completed, pending],
        [
            ProgramStatus::Idle,
            ProgramStatus::Done,
            ProgramStatus::Working
        ]
    );
}
