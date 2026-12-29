use codex_protocol::models::FunctionCallOutputPayload;
use codex_protocol::models::ResponseInputItem;
use codex_tools::ToolOutput;
use codex_tools::ToolPayload;
use pretty_assertions::assert_eq;
use serde_json::json;
use std::sync::Arc;

use super::HistoryNotesToolOutput;
use super::history_notes_tools;
#[test]
fn preserves_images_in_code_mode_without_logging_bytes() {
    let result = json!({
        "content": "history",
        "attachments": [
            {"type": "input_image", "image_url": "data:image/png;base64,cG5n", "detail": "original"},
            {"type": "input_image", "image_url": "data:image/jpeg;base64,anBlZw==", "detail": "low"},
            {"type": "input_image", "image_url": "data:image/gif;base64,Z2lm"},
        ]
    });
    let output = HistoryNotesToolOutput::new(result.clone()).expect("valid image output");
    assert_eq!(output.log_output(), "null");
    let payload = ToolPayload::Function {
        arguments: "{}".to_string(),
    };
    assert_eq!(
        output.to_response_item("call-1", &payload),
        ResponseInputItem::FunctionCallOutput {
            call_id: "call-1".to_string(),
            output: FunctionCallOutputPayload::from_text("[Memento result]".into()),
        }
    );
    assert_eq!(output.code_mode_result(&payload).into_json(), result);
}

#[test]
fn accepts_empty_attachments_and_plaintext_results() {
    for result in [
        json!({"content": "history", "attachments": []}),
        json!({"content": "plaintext result"}),
    ] {
        let output = HistoryNotesToolOutput::new(result.clone()).expect("valid output");
        assert_eq!(
            output
                .code_mode_result(&ToolPayload::Function {
                    arguments: "{}".to_string()
                })
                .into_json(),
            result,
        );
    }
}

#[test]
fn sparse_catalog_messages_preserve_defaults_and_explicit_empty_descriptions() {
    let spec = super::tool_spec::<crate::requests::NotesReadFile>;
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
        writes: Default::default(),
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
