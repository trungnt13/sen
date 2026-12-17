use std::sync::Arc;

use codex_config::LoaderOverrides;
use codex_core::config::Config;
use codex_core::config::ConfigBuilder;
use codex_core::config::TokenBudgetConfig;
use codex_extension_api::ContentItemKind;
use codex_extension_api::ConversationHistory;
use codex_extension_api::ExtensionData;
use codex_extension_api::ExtensionRegistry;
use codex_extension_api::ExtensionRegistryBuilder;
use codex_extension_api::NoopTurnItemEmitter;
use codex_extension_api::PromptFragment;
use codex_extension_api::PromptSlot;
use codex_extension_api::ThreadStartInput;
use codex_extension_api::ToolCall;
use codex_extension_api::ToolCallSource;
use codex_extension_api::ToolExecutor;
use codex_extension_api::ToolName;
use codex_extension_api::ToolPayload;
use codex_history_notes_extension::install;
use codex_protocol::AgentPath;
use codex_protocol::ThreadId;
use codex_protocol::models::ResponseInputItem;
use codex_protocol::openai_models::NotesToolMessages;
use codex_protocol::openai_models::ToolMessage;
use codex_protocol::protocol::SessionSource;
use codex_protocol::protocol::SubAgentSource;
use codex_protocol::protocol::TruncationPolicy;
use pretty_assertions::assert_eq;
use serde_json::json;
use tempfile::TempDir;

type TestResult = Result<(), Box<dyn std::error::Error>>;
const THREAD_HINT: &str =
    "Recent notes (up to 5, most-recent first):\n- /root/worker/notes/latest.md (14 UTF-8 bytes)";

#[tokio::test]
async fn installed_extension_exposes_and_invokes_history_notes_tools() -> TestResult {
    let codex_home = TempDir::new()?;
    let mut config = ConfigBuilder::default()
        .loader_overrides(LoaderOverrides::without_managed_config_for_tests())
        .codex_home(codex_home.path().to_path_buf())
        .build()
        .await?;
    config.token_budget = Some(TokenBudgetConfig {
        use_history_notes_extension: true,
        ..TokenBudgetConfig::default()
    });
    let mut builder = ExtensionRegistryBuilder::<Config>::new();
    install(
        &mut builder,
        std::sync::Weak::new(),
        config.sqlite_config().clone(),
    );
    let registry = builder.build();
    let session_store = ExtensionData::new(ThreadId::new().to_string());
    let thread_store = ExtensionData::new(ThreadId::new().to_string());
    let session_source = SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
        parent_thread_id: ThreadId::new(),
        depth: 1,
        agent_path: Some(AgentPath::root().join("worker").expect("agent path")),
        agent_nickname: None,
        agent_role: None,
    });

    for contributor in registry.thread_lifecycle_contributors() {
        contributor
            .on_thread_start(ThreadStartInput {
                config: &config,
                session_source: &session_source,
                persistent_thread_state_available: true,
                environments: &[],
                mcp_resource_client: None,
                extension_metrics: None,
                session_store: &session_store,
                thread_store: &thread_store,
            })
            .await;
    }

    let tools = exposed_tools(&registry, &session_store, &thread_store);
    assert_eq!(
        tools
            .iter()
            .map(|tool| tool.tool_name())
            .collect::<Vec<_>>(),
        vec![
            ToolName::namespaced("local_history", "list_windows"),
            ToolName::namespaced("local_history", "list_items"),
            ToolName::namespaced("local_history", "read_item"),
            ToolName::namespaced("local_history", "search_contents"),
            ToolName::namespaced("local_notes", "list_files_by_prefix"),
            ToolName::namespaced("local_notes", "read_file"),
            ToolName::namespaced("local_notes", "search_contents"),
            ToolName::namespaced("local_notes", "append_to_file"),
            ToolName::namespaced("local_notes", "write_file"),
        ]
    );

    // Existing executors retain the catalog snapshot selected for their step.
    let step_store = ExtensionData::new("step-1");
    let mut messages = NotesToolMessages {
        read_file: Some(ToolMessage {
            description: Some("Catalog read instructions".into()),
            ..Default::default()
        }),
        ..Default::default()
    };
    step_store.insert(messages.clone());
    let catalog_tools =
        registry.tool_contributors()[0].tools_for_step(&session_store, &thread_store, &step_store);
    let captured_tool = catalog_tools
        .iter()
        .find(|tool| tool.tool_name() == ToolName::namespaced("local_notes", "read_file"))
        .expect("notes.read_file should be exposed");
    let captured_spec = captured_tool.spec();
    messages.read_file.as_mut().expect("read_file").description = Some("".into());
    step_store.insert(messages);
    let next_tools =
        registry.tool_contributors()[0].tools_for_step(&session_store, &thread_store, &step_store);
    assert_ne!(
        next_tools
            .iter()
            .find(|tool| tool.tool_name() == ToolName::namespaced("local_notes", "read_file"))
            .expect("notes.read_file should be exposed")
            .spec(),
        captured_spec
    );
    assert_eq!(captured_tool.spec(), captured_spec);

    let write = ToolName::namespaced("local_notes", "write_file");
    tools
        .iter()
        .find(|tool| tool.tool_name() == write)
        .unwrap()
        .handle(tool_call(
            write,
            json!({"path":"latest.md","text":"line 1\nline 2\n"}),
        ))
        .await?;
    let read_file = tools
        .iter()
        .find(|tool| tool.tool_name() == ToolName::namespaced("local_notes", "read_file"))
        .expect("notes.read_file should be exposed");
    let call = tool_call(
        ToolName::namespaced("local_notes", "read_file"),
        json!({
            "path": "latest.md",
            "future_catalog_parameter": 42,
        }),
    );
    let output = read_file.handle(call.clone()).await?;
    let ResponseInputItem::FunctionCallOutput { output, .. } =
        output.to_response_item(&call.call_id, &call.payload)
    else {
        panic!("expected function-call output");
    };
    let result: serde_json::Value = serde_json::from_str(output.text_content().unwrap())?;
    assert_eq!(result["text"], "line 1\nline 2\n");

    let hints = registry.context_contributors()[0]
        .contribute_thread_context(&session_store, &thread_store, &step_store)
        .await;
    assert_eq!(
        hints,
        vec![PromptFragment::tool(
            PromptSlot::ContextWindow,
            THREAD_HINT,
            ContentItemKind("notes.thread_hint".to_string()),
            "local_notes".to_string(),
        )]
    );

    let mut disabled_config = config.clone();
    disabled_config.token_budget = None;
    for contributor in registry.config_contributors() {
        contributor.on_config_changed(&session_store, &thread_store, &config, &disabled_config);
    }
    assert!(exposed_tools(&registry, &session_store, &thread_store).is_empty());
    assert!(
        registry.context_contributors()[0]
            .contribute_thread_context(&session_store, &thread_store, &step_store)
            .await
            .is_empty()
    );

    Ok(())
}

fn exposed_tools(
    registry: &ExtensionRegistry<Config>,
    session_store: &ExtensionData,
    thread_store: &ExtensionData,
) -> Vec<Arc<dyn ToolExecutor>> {
    registry
        .tool_contributors()
        .iter()
        .flat_map(|contributor| contributor.tools(session_store, thread_store))
        .collect()
}

fn tool_call(tool_name: ToolName, arguments: serde_json::Value) -> ToolCall<'static> {
    ToolCall {
        turn_id: "turn-1".to_string(),
        call_id: "call-read-file".to_string(),
        tool_name,
        model: "gpt-test".to_string(),
        codex_turn_metadata: None,
        truncation_policy: TruncationPolicy::Bytes(1024),
        source: ToolCallSource::Direct,
        conversation_history: ConversationHistory::default(),
        turn_item_emitter: Arc::new(NoopTurnItemEmitter),
        attachment_store: codex_core::passthrough_image_store(),
        ephemeral: false,
        environments: Vec::new(),
        payload: ToolPayload::Function {
            arguments: arguments.to_string(),
        },
    }
}
