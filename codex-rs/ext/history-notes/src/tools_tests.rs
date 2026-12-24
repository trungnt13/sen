use codex_protocol::models::FunctionCallOutputContentItem;
use codex_protocol::models::FunctionCallOutputPayload;
use codex_protocol::models::ImageDetail;
use codex_protocol::models::ImageReference;
use codex_protocol::models::ResponseInputItem;
use codex_tools::ToolOutput;
use codex_tools::ToolPayload;
use pretty_assertions::assert_eq;
use serde_json::json;
use std::sync::Arc;

use super::HistoryNotesToolOutput;
use super::history_notes_tools;
#[test]
fn preserves_images_as_separate_output_items_without_logging_bytes() {
    let output = HistoryNotesToolOutput::new(json!({
        "text": "history",
        "images": [
            {"data": "cG5n", "mime_type": "image/png", "detail": "original"},
            {"data": "anBlZw==", "mime_type": "image/jpeg", "detail": "low"},
            {"data": "Z2lm", "mime_type": "image/gif"},
            {"data": "d2VicA==", "mime_type": "image/webp", "detail": null}
        ]
    }))
    .expect("valid image output");
    assert_eq!(output.log_output(), json!({"text": "history"}).to_string());
    assert_eq!(
        output.to_response_item(
            "call-1",
            &ToolPayload::Function {
                arguments: "{}".to_string()
            }
        ),
        ResponseInputItem::FunctionCallOutput {
            call_id: "call-1".to_string(),
            output: FunctionCallOutputPayload::from_content_items(vec![
                FunctionCallOutputContentItem::InputText {
                    text: json!({"text":"history"}).to_string()
                },
                FunctionCallOutputContentItem::InputImage {
                    image: ImageReference::Inline {
                        image_url: Arc::from("data:image/png;base64,cG5n")
                    },
                    detail: Some(ImageDetail::Original)
                },
                FunctionCallOutputContentItem::InputImage {
                    image: ImageReference::Inline {
                        image_url: Arc::from("data:image/jpeg;base64,anBlZw==")
                    },
                    detail: Some(ImageDetail::Low)
                },
                FunctionCallOutputContentItem::InputImage {
                    image: ImageReference::Inline {
                        image_url: Arc::from("data:image/gif;base64,Z2lm")
                    },
                    detail: None
                },
                FunctionCallOutputContentItem::InputImage {
                    image: ImageReference::Inline {
                        image_url: Arc::from("data:image/webp;base64,d2VicA==")
                    },
                    detail: None
                },
            ])
        }
    );
}

#[test]
fn accepts_empty_attachments_and_legacy_plaintext_results() {
    for (result, expected) in [
        (
            json!({"text": "history", "images": []}),
            FunctionCallOutputPayload::from_text(json!({"text":"history"}).to_string()),
        ),
        (
            json!({"text": "legacy result"}),
            FunctionCallOutputPayload::from_text(json!({"text": "legacy result"}).to_string()),
        ),
    ] {
        let output = HistoryNotesToolOutput::new(result).expect("valid output");
        assert_eq!(
            output.to_response_item(
                "call-1",
                &ToolPayload::Function {
                    arguments: "{}".to_string()
                }
            ),
            ResponseInputItem::FunctionCallOutput {
                call_id: "call-1".to_string(),
                output: expected
            }
        );
    }
}

#[test]
fn rejects_malformed_attachments_instead_of_silently_dropping_them() {
    for images in [
        json!(null),
        json!({}),
        json!([null]),
        json!([{"mime_type": "image/png"}]),
        json!([{"data": "private-image-bytes"}]),
        json!([{"data": "private-image-bytes", "mime_type": "image/png", "detail": "invalid"}]),
    ] {
        let result = HistoryNotesToolOutput::new(json!({"text": "history", "images": images}));
        let Err(codex_extension_api::FunctionCallError::RespondToModel(message)) = result else {
            panic!("expected a model-facing image error");
        };
        assert_eq!(message, "History backend returned invalid image content.");
    }
}

#[test]
fn sparse_catalog_messages_preserve_defaults_and_explicit_empty_descriptions() {
    let spec = super::tool_spec::<crate::requests::NotesReadFile, serde_json::Value>;
    let mut expected = spec(/*namespace_description*/ None, /*message*/ None);
    let codex_tools::ToolSpec::Namespace(namespace) = &mut expected else {
        panic!("expected namespace");
    };
    namespace.description.clear();
    let codex_tools::ResponsesApiNamespaceTool::Function(tool) = &mut namespace.tools[0] else {
        panic!("expected function");
    };
    tool.description.clear();
    let messages = codex_protocol::openai_models::NotesToolMessages {
        namespace_description: Some("".into()),
        read_file: Some(codex_protocol::openai_models::ToolMessage {
            description: Some("".into()),
            parameters: Some("".into()),
        }),
        ..Default::default()
    };
    assert_eq!(
        spec(
            messages.namespace_description.as_deref(),
            messages.read_file.as_ref()
        ),
        expected
    );
}

#[tokio::test]
async fn bundled_tool_contracts() {
    let sqlite =
        codex_state::SqliteConfig::new_for_testing(std::env::temp_dir().try_into().unwrap());
    let thread = codex_protocol::ThreadId::new();
    let backend = crate::backend::LocalBackend {
        manager: std::sync::Weak::new(),
        notes: Arc::new(
            crate::notes::Notes::open(&sqlite, /*ephemeral*/ true)
                .await
                .unwrap(),
        ),
        session: thread.into(),
        thread,
        agent: codex_protocol::AgentPath::root(),
    };
    let specs: Vec<_> = history_notes_tools(
        &backend,
        codex_core::config::HistoryNotesConfig {
            history: true,
            notes: true,
            ..Default::default()
        },
        &codex_extension_api::ExtensionData::new("step"),
    )
    .iter()
    .map(|tool| tool.spec())
    .collect();
    insta::assert_snapshot!(serde_json::to_string_pretty(&specs).unwrap());
}
