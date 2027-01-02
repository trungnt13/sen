use codex_analytics::IncompleteReason;
use codex_direct_tool_timing::ToolBatchTiming;
use codex_direct_tool_timing::ToolTimingGuard;
use codex_features::Feature;
use codex_utils_critical_path::CriticalPath;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use std::time::Instant;

use codex_protocol::request_user_input::RequestUserInputArgs;
use codex_protocol::request_user_input::RequestUserInputResponse;
use futures::FutureExt;
use pretty_assertions::assert_eq;
use tokio::sync::watch;

use super::tests::make_session_and_context_with_rx;
use crate::state::ActiveTurn;
use codex_protocol::protocol::EventMsg;

fn start_timing(
    turn: &mut Arc<super::turn_context::TurnContext>,
    enabled: bool,
) -> (Arc<ToolTimingGuard>, Instant) {
    Arc::make_mut(&mut Arc::get_mut(turn).expect("unique test turn").config)
        .features
        .set_enabled(Feature::CriticalPathTiming, enabled)
        .unwrap();
    let start = Instant::now();
    let owner = turn
        .turn_timing_state
        .direct_tool_timings
        .start_turn_direct_call(
            "call-1",
            &turn.sub_id,
            ToolBatchTiming::default(),
            start,
            Some(CriticalPath::default()),
        );
    (owner, start)
}

fn assert_user_wait(owner: &ToolTimingGuard, start: Instant, enabled: bool) {
    let completed = owner.finish().unwrap();
    let totals = completed.path.unwrap().durations(start, completed.ended_at);
    assert_eq!(totals.user_wait > Duration::ZERO, enabled);
}

async fn wait_until_held(pause_state: &mut watch::Receiver<bool>) {
    pause_state
        .wait_for(|paused| *paused)
        .await
        .expect("elicitation service should remain available");
}

async fn wait_until_released(pause_state: &mut watch::Receiver<bool>) {
    pause_state
        .wait_for(|paused| !*paused)
        .await
        .expect("elicitation service should remain available");
}

#[test_case::test_case(true, true, false; "blocking")]
#[test_case::test_case(true, false, false; "nonblocking_ui_label")]
#[test_case::test_case(true, true, true; "cancelled")]
#[test_case::test_case(false, true, false; "capture_off")]
#[tokio::test]
async fn request_user_input_holds_an_elicitation_until_response(
    capture: bool,
    blocking: bool,
    cancel: bool,
) {
    let (session, mut turn_context, events) = make_session_and_context_with_rx().await;
    let (timing, timing_start) = start_timing(&mut turn_context, capture);
    *session.active_turn.lock().await = Some(ActiveTurn::default());
    let mut pause_state = session.subscribe_elicitation_pause_state();

    let request = tokio::spawn({
        let session = session.clone();
        let turn_context = turn_context.clone();
        async move {
            session
                .request_user_input(
                    turn_context.as_ref(),
                    "call-1".to_string(),
                    RequestUserInputArgs {
                        questions: Vec::new(),
                        is_blocking: blocking,
                        auto_resolution_ms: None,
                    },
                )
                .await
        }
    });

    let EventMsg::RequestUserInput(prompt) =
        events.recv().await.expect("request user input event").msg
    else {
        panic!("expected question")
    };
    wait_until_held(&mut pause_state).await;

    if cancel {
        request.abort();
        assert!(matches!(request.await, Err(error) if error.is_cancelled()));
        wait_until_released(&mut pause_state).await;
        assert_user_wait(&timing, timing_start, capture);
        return;
    }
    let response = RequestUserInputResponse {
        answers: HashMap::new(),
    };
    session
        .answer_question(prompt.reply_id.unwrap(), response)
        .await;

    request.await.expect("request user input task");
    wait_until_released(&mut pause_state).await;
    assert_user_wait(&timing, timing_start, capture);
}

#[test_case::test_case(true; "enabled_unowned_wait_is_incomplete")]
#[test_case::test_case(false; "disabled_unowned_wait_is_unchanged")]
#[tokio::test]
async fn unowned_human_wait_does_not_claim_a_complete_path(capture: bool) {
    let (session, mut turn_context, _rx) = make_session_and_context_with_rx().await;
    let (_tool_timing, _) = start_timing(&mut turn_context, capture);
    turn_context.turn_timing_state.enable_critical_path();
    turn_context
        .turn_timing_state
        .mark_turn_started(Instant::now())
        .await;
    assert!(
        turn_context
            .turn_timing_state
            .snapshot_path(Instant::now())
            .is_some()
    );
    assert!(
        session
            .user_wait_timing_owner(&turn_context, Some("unknown-call"))
            .is_none()
    );
    assert!(
        session
            .start_user_wait_timing(&turn_context, /*owner*/ None)
            .is_none()
    );
    assert_eq!(
        turn_context
            .turn_timing_state
            .snapshot_path(Instant::now())
            .is_none(),
        capture
    );
    assert_eq!(
        turn_context.turn_timing_state.incomplete_reasons().first(),
        capture.then_some(&IncompleteReason::UnattributedUserWait)
    );
}

#[tokio::test]
async fn withdrawing_a_question_closes_only_its_callback() {
    let (session, turn, events) = make_session_and_context_with_rx().await;
    let (thread, submissions) = super::tests::make_thread_for_session(
        Arc::clone(&session),
        &turn,
        events.clone(),
        super::SessionSource::Exec,
    )
    .await;
    let thread = Arc::new(thread);
    *session.active_turn.lock().await = Some(ActiveTurn::default());
    let ask = || {
        session.request_user_input(
            &turn,
            "same".into(),
            RequestUserInputArgs {
                questions: vec![],
                is_blocking: true,
                auto_resolution_ms: None,
            },
        )
    };
    let mut first = Box::pin(ask());
    let event = tokio::select! {
        _ = &mut first => panic!("completed before reply"),
        event = events.recv() => event.unwrap(),
    };
    let EventMsg::RequestUserInput(old) = event.msg else {
        panic!("expected question")
    };
    let reply = thread.question_reply(&old).await.unwrap();
    assert!(thread.question_reply(&old).await.is_none());
    let mut second = Box::pin(ask());
    let event = tokio::select! {
        _ = &mut second => panic!("completed before reply"),
        event = events.recv() => event.unwrap(),
    };
    let EventMsg::RequestUserInput(new) = event.msg else {
        panic!("expected question")
    };
    let current = thread.question_reply(&new).await.unwrap();
    drop(first);
    assert_eq!(reply.closed().now_or_never(), Some(()));
    assert!(current.closed().now_or_never().is_none());

    // A racing late answer cannot take the new wait, even with identical IDs.
    reply
        .send(RequestUserInputResponse {
            answers: HashMap::new(),
        })
        .await
        .unwrap();
    let super::SubmissionOp::Answer(answer) = submissions.recv().await.unwrap().op else {
        panic!("expected reply")
    };
    answer.dispatch(&session).await;
    assert!(futures::poll!(&mut second).is_pending());
    drop(current);
    assert_eq!(second.now_or_never(), Some(None));
}
