use super::*;
use crate::session::tests::make_session_and_context;
use codex_protocol::protocol::FileChange;
use pretty_assertions::assert_eq;
use std::collections::HashMap;
use std::sync::Arc;

#[tokio::test]
async fn diff_consumer_streams_apply_patch_changes() {
    let (_session, turn) = make_session_and_context().await;
    let step = StepContext::for_test(Arc::new(turn));
    let mut consumer = ApplyPatchArgumentDiffConsumer::default();
    assert!(
        consumer
            .push_delta(&step, "call-1".to_string(), "*** Begin Patch\n")
            .is_none()
    );

    let event = consumer
        .push_delta(
            &step,
            "call-1".to_string(),
            "*** Add File: hello.txt\n+hello",
        )
        .expect("progress event");
    assert_eq!(
        (event.call_id, event.changes),
        (
            "call-1".to_string(),
            HashMap::from([(
                "hello.txt".to_owned(),
                FileChange::Add {
                    content: String::new(),
                },
            )]),
        )
    );

    assert!(
        consumer
            .push_delta(&step, "call-1".to_string(), "\n+world")
            .is_none()
    );
    assert!(
        consumer
            .push_delta(&step, "call-1".to_string(), "\n*** End Patch")
            .is_none()
    );

    let event = consumer
        .finish_update_on_complete()
        .expect("finish parser")
        .expect("progress event");
    assert_eq!(
        (event.call_id, event.changes),
        (
            "call-1".to_string(),
            HashMap::from([(
                "hello.txt".to_owned(),
                FileChange::Add {
                    content: "hello\nworld\n".to_string(),
                },
            )]),
        )
    );
}

#[tokio::test]
async fn diff_consumer_streams_apply_patch_changes_with_environment_header() {
    let (_session, turn) = make_session_and_context().await;
    let step = StepContext::for_test(Arc::new(turn));
    let mut consumer = ApplyPatchArgumentDiffConsumer::default();
    assert!(
        consumer
            .push_delta(
                &step,
                "call-1".to_string(),
                "*** Begin Patch\n*** Environment ID: remote\n",
            )
            .is_none()
    );

    let event = consumer
        .push_delta(
            &step,
            "call-1".to_string(),
            "*** Add File: hello.txt\n+hello",
        )
        .expect("progress event");
    // The header named an unselected environment. Do not use the local cwd.
    assert_eq!(event.environment_cwd, None);
    assert_eq!(
        event.changes,
        HashMap::from([(
            "hello.txt".to_owned(),
            FileChange::Add {
                content: String::new(),
            },
        )])
    );
}

#[tokio::test]
async fn diff_consumer_sends_next_update_after_buffer_interval() {
    let (_session, turn) = make_session_and_context().await;
    let step = StepContext::for_test(Arc::new(turn));
    let mut consumer = ApplyPatchArgumentDiffConsumer::default();
    consumer.push_delta(&step, "call-1".to_string(), "*** Begin Patch\n");
    let first = consumer
        .push_delta(
            &step,
            "call-1".to_string(),
            "*** Add File: hello.txt\n+hello",
        )
        .expect("first progress event");
    assert_eq!(
        first.changes,
        HashMap::from([(
            "hello.txt".to_owned(),
            FileChange::Add {
                content: String::new(),
            },
        )])
    );

    consumer.last_sent_at =
        Some(std::time::Instant::now() - APPLY_PATCH_ARGUMENT_DIFF_BUFFER_INTERVAL);
    let second = consumer
        .push_delta(&step, "call-1".to_string(), "\n+world")
        .expect("second progress event");
    assert_eq!(
        second.changes,
        HashMap::from([(
            "hello.txt".to_owned(),
            FileChange::Add {
                content: "hello\n".to_string(),
            },
        )])
    );
}
