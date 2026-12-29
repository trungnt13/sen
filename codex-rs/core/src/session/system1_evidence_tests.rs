use super::*;
use codex_history::CodexHarnessMetadata;
use codex_protocol::models::ContentItem;
use codex_protocol::models::FunctionCallOutputPayload;
use pretty_assertions::assert_eq;

fn message(
    role: &str,
    content: Vec<ContentItem>,
    metadata: Option<CodexHarnessMetadata>,
) -> ResponseItemEnvelope {
    ResponseItemEnvelope {
        item: ResponseItem::Message {
            id: None,
            role: role.to_string(),
            encrypted_content: None,
            status: None,
            content: content.into(),
            phase: None,
            internal_chat_message_metadata_passthrough: None,
        }
        .into(),
        metadata,
    }
}

#[test]
fn basic_evidence_includes_task_steering_and_latest_result() {
    let input = |text: &str| TurnInput::UserInput {
        content: vec![ResolvedUserInput::Text {
            text: text.to_string(),
            text_elements: Vec::new(),
        }],
        client_id: None,
        metadata: Default::default(),
    };
    let mut history: Vec<ResponseItemEnvelope> = vec![
        message(
            "user",
            vec![ContentItem::InputText {
                text: "Review performance.".to_string(),
            }],
            Some(CodexHarnessMetadata {
                user_input_order: Some(0),
                ..Default::default()
            }),
        ),
        message(
            "assistant",
            vec![ContentItem::OutputText {
                text: "I will check the measurements.".to_string(),
                annotations: None,
                logprobs: None,
            }],
            /*metadata*/ None,
        ),
        ResponseItem::FunctionCallOutput {
            id: None,
            call_id: Some("measurements".to_string()),
            name: None,
            namespace: None,
            output: FunctionCallOutputPayload::from_text("Latency: 100 ms.".to_string()),
            internal_chat_message_metadata_passthrough: None,
        }
        .into(),
    ];
    Arc::make_mut(&mut history[2].item).set_turn_id_if_missing("turn");
    let mut evidence = System1Evidence::default();
    evidence.ingest(
        &input("Review performance."),
        /*limit*/ 8192,
        /*include_images*/ false,
    );
    evidence.ingest(
        &input("Review documentation only."),
        /*limit*/ 8192,
        /*include_images*/ false,
    );
    assert_eq!(
        evidence.render("turn", &history, /*limit*/ 8192),
        "Latest user message:\nReview documentation only.\nOriginal task:\nReview performance.\nLatest tool output:\nLatency: 100 ms.",
    );
    evidence.ingest(
        &input("Review performance."),
        /*limit*/ 8192,
        /*include_images*/ false,
    );
    assert_eq!(
        evidence.render("turn", &history, /*limit*/ 8192),
        "Latest user message:\nReview performance.\nLatest tool output:\nLatency: 100 ms.",
    );
    assert_eq!(
        evidence.original.as_ref().unwrap().text,
        "Review performance."
    );
    assert!(!evidence.encrypted_task_unavailable);
}

#[test]
fn basic_evidence_respects_configured_context_budget() {
    // The total budget bounds Unicode text even when the tool excerpt has its own cap.
    let input = TurnInput::UserInput {
        content: vec![ResolvedUserInput::Text {
            text: "界".repeat(/*n*/ 32768),
            text_elements: Vec::new(),
        }],
        client_id: None,
        metadata: Default::default(),
    };
    let mut result = ResponseItem::FunctionCallOutput {
        id: None,
        call_id: Some("measurements".to_string()),
        name: None,
        namespace: None,
        output: FunctionCallOutputPayload::from_text("é".repeat(/*n*/ 32768)),
        internal_chat_message_metadata_passthrough: None,
    };
    result.set_turn_id_if_missing("turn");
    let history = vec![result.into()];
    let mut evidence = System1Evidence::default();
    evidence.ingest(&input, /*limit*/ 32768, /*include_images*/ false);
    let text = evidence.render("turn", &history, /*limit*/ 32768);
    assert!(text.len() <= 32768);
    assert!(text.starts_with("Latest user message:\n界"));
    let (task, excerpt) = text.split_once("\nLatest tool output:\n").unwrap();
    assert!(excerpt.len() <= 2048);
    assert!(excerpt.starts_with('é') && excerpt.ends_with('é'));
    assert!(excerpt.contains("[truncated]"));

    assert_eq!(
        evidence.render("next-turn", &history, /*limit*/ 32768),
        task
    );
}
