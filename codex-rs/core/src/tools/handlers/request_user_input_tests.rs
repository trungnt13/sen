use super::*;
use crate::session::step_context::StepContext;
use crate::session::tests::make_session_and_context;
use crate::session::tests::make_session_and_context_with_rx;
use crate::session::tests::update_selected_settings_for_test;
use crate::session::tests::update_turn_settings_for_test;
use crate::state::ActiveTurn;
use crate::tools::context::ToolInvocation;
use crate::tools::context::ToolPayload;
use crate::turn_diff_tracker::TurnDiffTracker;
use codex_protocol::protocol::EventMsg;
use codex_protocol::request_user_input::RequestUserInputAnswer;
use codex_protocol::request_user_input::RequestUserInputResponse;
use pretty_assertions::assert_eq;
use serde_json::json;
use std::collections::HashMap;
use std::sync::Arc;
use test_case::test_case;
use tokio::sync::Mutex;

#[tokio::test]
async fn request_user_input_rejects_restricted_threads() {
    let (session, mut turn) = make_session_and_context().await;
    turn.root_capabilities_restricted = true;
    let turn = Arc::new(turn);

    let result = RequestUserInputHandler {
        available_modes: Vec::new(),
    }
    .handle(ToolInvocation {
        session: Arc::new(session),
        step_context: StepContext::for_test(Arc::clone(&turn)),
        cancellation_token: tokio_util::sync::CancellationToken::new(),
        tracker: Arc::new(Mutex::new(TurnDiffTracker::default())),
        call_id: "call-1".into(),
        tool_name: codex_tools::ToolName::plain(REQUEST_USER_INPUT_TOOL_NAME),
        source: crate::tools::context::ToolCallSource::Direct,
        native_call: None,
        environments: Default::default(),
        payload: ToolPayload::Function {
            arguments: json!({
                "questions": [{
                    "header": "Hdr",
                    "question": "Pick one",
                    "id": "pick_one",
                    "options": [
                        {
                            "label": "A",
                            "description": "A"
                        },
                        {
                            "label": "B",
                            "description": "B"
                        }
                    ]
                }]
            })
            .to_string(),
        },
    })
    .await;

    let Err(err) = result else {
        panic!("restricted request_user_input should fail");
    };
    assert_eq!(
        err,
        FunctionCallError::RespondToModel(
            "request_user_input can only be used by the root thread".to_string(),
        )
    );
}

#[test_case(None; "empty")]
#[test_case(Some(("other_question", "A".to_owned())); "unrequested question")]
#[test_case(Some(("pick_one", " ".to_owned())); "blank answer")]
#[test_case(Some(("pick_one", "A".to_owned())); "genuine answer")]
#[test_case(Some(("pick_one", "A\nB".to_owned())); "short multiline answer")]
#[test_case(Some(("pick_one", "x\n".repeat(/*n*/ 900))); "oversized multiline answer")]
#[tokio::test]
async fn request_user_input_sets_non_blocking_outside_plan_mode(answer: Option<(&str, String)>) {
    let (session, turn, events) = make_session_and_context_with_rx().await;
    *session.active_turn.lock().await = Some(ActiveTurn::default());

    let request = tokio::spawn({
        let session = Arc::clone(&session);
        let turn = Arc::clone(&turn);
        async move {
            RequestUserInputHandler {
                available_modes: vec![ModeKind::Default],
            }
            .handle(ToolInvocation {
                session,
                step_context: StepContext::for_test(Arc::clone(&turn)),
                cancellation_token: tokio_util::sync::CancellationToken::new(),
                tracker: Arc::new(Mutex::new(TurnDiffTracker::default())),
                call_id: "call-1".into(),
                tool_name: codex_tools::ToolName::plain(REQUEST_USER_INPUT_TOOL_NAME),
                source: crate::tools::context::ToolCallSource::Direct,
                native_call: None,
                environments: Default::default(),
                payload: ToolPayload::Function {
                    arguments: json!({
                        "questions": [{
                            "header": "Hdr",
                            "question": "Pick one",
                            "id": "pick_one",
                            "options": [
                                {
                                    "label": "A",
                                    "description": "A"
                                },
                                {
                                    "label": "B",
                                    "description": "B"
                                }
                            ]
                        }]
                    })
                    .to_string(),
                },
            })
            .await
        }
    });

    let event = events.recv().await.expect("request_user_input event");
    let EventMsg::RequestUserInput(request_event) = event.msg else {
        panic!("expected request_user_input event");
    };
    assert_eq!(request_event.call_id, "call-1");
    assert!(!request_event.is_blocking);

    let response = RequestUserInputResponse {
        answers: answer
            .into_iter()
            .map(|(id, answer)| {
                (
                    id.to_owned(),
                    RequestUserInputAnswer {
                        answers: vec![answer],
                    },
                )
            })
            .collect(),
    };
    session
        .answer_question(request_event.reply_id.unwrap(), response.clone())
        .await;
    let output = request
        .await
        .expect("request_user_input handler task should finish")
        .expect("request_user_input handler should succeed");
    assert!(output.success_for_logging());
    assert_eq!(
        serde_json::from_str::<RequestUserInputResponse>(&output.log_output()).unwrap(),
        response
    );
}

#[tokio::test]
async fn request_user_input_sets_blocking_from_turn_mode() {
    let (session, mut turn, events) = make_session_and_context_with_rx().await;
    update_turn_settings_for_test(
        Arc::get_mut(&mut turn).expect("turn context should be uniquely owned"),
        |settings| {
            update_selected_settings_for_test(settings, |selected| {
                selected.collaboration_mode.mode = ModeKind::Plan;
            });
        },
    );
    *session.active_turn.lock().await = Some(ActiveTurn::default());

    let request = tokio::spawn({
        let session = Arc::clone(&session);
        let turn = Arc::clone(&turn);
        async move {
            RequestUserInputHandler {
                available_modes: vec![ModeKind::Plan],
            }
            .handle(ToolInvocation {
                session,
                step_context: StepContext::for_test(Arc::clone(&turn)),
                cancellation_token: tokio_util::sync::CancellationToken::new(),
                tracker: Arc::new(Mutex::new(TurnDiffTracker::default())),
                call_id: "call-1".into(),
                tool_name: codex_tools::ToolName::plain(REQUEST_USER_INPUT_TOOL_NAME),
                source: crate::tools::context::ToolCallSource::Direct,
                native_call: None,
                environments: Default::default(),
                payload: ToolPayload::Function {
                    arguments: json!({
                        "questions": [{
                            "header": "Hdr",
                            "question": "Pick one",
                            "id": "pick_one",
                            "options": [
                                {
                                    "label": "A",
                                    "description": "A"
                                },
                                {
                                    "label": "B",
                                    "description": "B"
                                }
                            ]
                        }]
                    })
                    .to_string(),
                },
            })
            .await
        }
    });

    let event = events.recv().await.expect("request_user_input event");
    let EventMsg::RequestUserInput(request_event) = event.msg else {
        panic!("expected request_user_input event");
    };
    assert_eq!(request_event.call_id, "call-1");
    assert!(request_event.is_blocking);

    session
        .answer_question(
            request_event.reply_id.unwrap(),
            RequestUserInputResponse {
                answers: HashMap::new(),
            },
        )
        .await;

    request
        .await
        .expect("request_user_input handler task should finish")
        .expect("request_user_input handler should succeed");
}
