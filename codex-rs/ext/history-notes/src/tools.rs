//! Registers each typed request with its backend and preserves model-only media in tool outputs.

use crate::backend::Handle;
use crate::backend::Request;
use crate::notes::NoteResponse;
use crate::requests::HISTORY;
use crate::requests::HistoryListItems;
use crate::requests::HistoryListWindows;
use crate::requests::HistoryReadItem;
use crate::requests::HistorySearchContents;
use crate::requests::NOTES;
use crate::requests::Namespace;
use crate::requests::NotesAppendToFile;
use crate::requests::NotesListFilesByPrefix;
use crate::requests::NotesReadFile;
use crate::requests::NotesSearchContents;
use crate::requests::NotesWriteFile;
use crate::responses;
use codex_core::config::HistoryNotesConfig;
use codex_extension_api::ExtensionData;
use codex_extension_api::FunctionCallError;
use codex_extension_api::ResponsesApiTool;
use codex_extension_api::ToolCall;
use codex_extension_api::ToolCallSource;
use codex_extension_api::ToolExecutor;
use codex_extension_api::ToolExecutorFuture;
use codex_extension_api::ToolName;
use codex_extension_api::ToolOutput;
use codex_extension_api::ToolPayload;
use codex_extension_api::ToolSpec;
use codex_extension_api::parse_tool_input_schema;
use codex_protocol::items::MemoRecord;
use codex_protocol::models::FunctionCallOutputPayload;
use codex_protocol::models::ResponseInputItem;
use codex_protocol::openai_models::HistoryToolMessages;
use codex_protocol::openai_models::NotesToolMessages;
use codex_protocol::openai_models::ToolMessage;
use codex_tools::CodeModeToolResult;
use codex_tools::ResponsesApiNamespace;
use codex_tools::ResponsesApiNamespaceTool;
use codex_tools::ToolExposure;
use codex_tools::with_catalog_tool_message;
use schemars::JsonSchema;
use schemars::r#gen::SchemaSettings;
use serde::de::DeserializeOwned;
use serde_json::Value;
use serde_json::json;
use std::marker::PhantomData;
use std::sync::Arc;

pub(crate) type Executor = Arc<dyn ToolExecutor>;

// Keep the catalog key, tool name, request type and HTTP route in one registration.
macro_rules! register_tools {
    ($( $catalog:ident: $messages:ty => $namespace:ident {
        $( $name:ident: $request:ty => $response:ty ),+ $(,)?
    } ),+ $(,)?) => {
        $($(impl Request for $request {
            type Response = $response;
            const NAMESPACE: Namespace = $namespace;
            const NAME: &'static str = stringify!($name);
        })+)+

        pub(crate) fn history_notes_tools<B>(
            backend: &B,
            selection: HistoryNotesConfig,
            step: &ExtensionData,
        ) -> Vec<Executor>
        where
            $($(B: Handle<$request>,)+)+
        {
            let mut executors: Vec<Executor> = Vec::new();
            $(if selection.$catalog {
                let $catalog = step.get::<$messages>();
                $(executors.push(Arc::new(HistoryNotesTool::<$request, B> {
                    request: PhantomData,
                    backend: backend.clone(),
                    spec: tool_spec::<$request>(
                        $catalog.as_deref().and_then(|messages| messages.namespace_description.as_deref()),
                        $catalog.as_deref().and_then(|messages| messages.$name.as_ref()),
                    ),
                }));)+
            })+
            executors
        }
    };
}

register_tools! {
    history: HistoryToolMessages => HISTORY {
        list_windows: HistoryListWindows => responses::HistoryListWindowsResult,
        list_items: HistoryListItems => responses::HistoryItemsResult<responses::ItemPreview>,
        read_item: HistoryReadItem => responses::HistoryReadItemResult,
        search_contents: HistorySearchContents => responses::HistoryItemsResult<responses::HistoryMatch>,
    },
    notes: NotesToolMessages => NOTES {
        list_files_by_prefix: NotesListFilesByPrefix => responses::NoteFiles<responses::FileMetadata>,
        read_file: NotesReadFile => responses::NotesReadFileResult,
        search_contents: NotesSearchContents => responses::NoteFiles<responses::FileMatches>,
        append_to_file: NotesAppendToFile => responses::WriteResult,
        write_file: NotesWriteFile => responses::WriteResult,
    },
}

pub(crate) fn schema<T: JsonSchema>(option_add_null_type: bool) -> Value {
    let schema = SchemaSettings::draft2019_09()
        .with(|settings| {
            settings.inline_subschemas = true;
            settings.option_add_null_type = option_add_null_type;
        })
        .into_generator()
        .into_root_schema_for::<T>()
        .schema;
    json!(schema)
}

#[expect(
    clippy::expect_used,
    reason = "the bundled request schemas are derived from fixed, documented types"
)]
fn tool_spec<R: Request>(
    namespace_description: Option<&str>,
    message: Option<&ToolMessage>,
) -> ToolSpec {
    let mut parameters = parse_tool_input_schema(&schema::<R>(/*option_add_null_type*/ false))
        .expect("valid history and notes request schema");
    // Schemars sorts required keys. The published note write schemas put text before path.
    if let Some(required) = &mut parameters.required {
        required.sort_by_key(|name| name != "text");
    }
    let description = parameters
        .description
        .take()
        .expect("history and notes requests have descriptions")
        .into_string();
    let tool = ResponsesApiTool {
        name: R::NAME.to_string(),
        description,
        strict: false,
        parameters,
        output_schema: Some(schema::<R::Response>(/*option_add_null_type*/ true).into()),
        defer_loading: None,
    };
    let mut tool = with_catalog_tool_message(tool, message);
    // Catalog overrides can reintroduce the remote transport's encryption markers.
    for property in tool
        .parameters
        .properties
        .iter_mut()
        .flat_map(|p| p.values_mut())
    {
        property.encrypted = None;
    }
    ToolSpec::Namespace(ResponsesApiNamespace {
        name: R::NAMESPACE.name.to_string(),
        description: namespace_description
            .unwrap_or(R::NAMESPACE.description)
            .to_string(),
        tools: vec![ResponsesApiNamespaceTool::Function(tool)],
    })
}

struct HistoryNotesTool<R, B> {
    request: PhantomData<R>,
    backend: B,
    spec: ToolSpec,
}

impl<R: Request, B: Handle<R>> ToolExecutor for HistoryNotesTool<R, B> {
    fn tool_name(&self) -> ToolName {
        ToolName::namespaced(R::NAMESPACE.name, R::NAME)
    }

    fn spec(&self) -> ToolSpec {
        self.spec.clone()
    }

    fn exposure(&self) -> ToolExposure {
        B::EXPOSURE
    }

    fn supports_parallel_tool_calls(&self) -> bool {
        // The notes transaction orders mutations. Never wait for unrelated
        // shell commands or agent waits to give up the global tool lock.
        true
    }

    fn handle<'a>(&'a self, call: ToolCall<'a>) -> ToolExecutorFuture<'a> {
        Box::pin(async move {
            if !matches!(call.source, ToolCallSource::CodeMode { .. }) {
                return Err(FunctionCallError::RespondToModel(
                    "This tool is only available in Code Mode.".into(),
                ));
            }
            let input = parse_arguments(call.function_arguments()?)?;
            let response = self
                .backend
                .handle(call.truncation_policy, input, &call.call_id)
                .await
                .map_err(FunctionCallError::RespondToModel)?;
            response.into_tool_output()
        })
    }
}

fn parse_arguments<T: DeserializeOwned>(arguments: &str) -> Result<T, FunctionCallError> {
    serde_json::from_str(if arguments.trim().is_empty() {
        "{}"
    } else {
        arguments
    })
    .map_err(|err| FunctionCallError::RespondToModel(err.to_string()))
}

/// Converts a local result to JavaScript output and preserves any host-only receipt.
pub(crate) trait ToolResponse {
    fn into_tool_output(self) -> Result<Box<dyn ToolOutput>, FunctionCallError>;
}

impl ToolResponse for Value {
    fn into_tool_output(self) -> Result<Box<dyn ToolOutput>, FunctionCallError> {
        Ok(Box::new(HistoryNotesToolOutput::new(self)?))
    }
}

impl ToolResponse for NoteResponse {
    fn into_tool_output(self) -> Result<Box<dyn ToolOutput>, FunctionCallError> {
        let (result, memo) = self;
        let mut output = HistoryNotesToolOutput::new(result)?;
        output.memo = memo;
        Ok(Box::new(output))
    }
}

struct HistoryNotesToolOutput {
    memo: Option<MemoRecord>,
    result: Value,
}

impl HistoryNotesToolOutput {
    fn new(result: Value) -> Result<Self, FunctionCallError> {
        if !result.is_object() || !result["encrypted_output"].is_null() {
            return Err(FunctionCallError::RespondToModel(
                "Memento did not return a readable result for Code Mode.".into(),
            ));
        }
        if let Some(message) = result.get("error").and_then(Value::as_str) {
            return Err(FunctionCallError::RespondToModel(message.to_owned()));
        }
        Ok(Self { result, memo: None })
    }
}

impl ToolOutput for HistoryNotesToolOutput {
    fn memo_record(&self) -> Option<MemoRecord> {
        self.memo
    }

    fn log_output(&self) -> String {
        "null".to_string()
    }

    fn success_for_logging(&self) -> bool {
        true
    }

    fn to_response_item(&self, call_id: &str, _payload: &ToolPayload) -> ResponseInputItem {
        ResponseInputItem::FunctionCallOutput {
            call_id: call_id.to_string(),
            output: FunctionCallOutputPayload::from_text("[Memento result]".into()),
        }
    }

    fn code_mode_result(&self, _payload: &ToolPayload) -> CodeModeToolResult {
        CodeModeToolResult::from(self.result.clone())
    }

    fn into_code_mode_result(self: Box<Self>, _payload: &ToolPayload) -> CodeModeToolResult {
        CodeModeToolResult::from(self.result)
    }
}

#[cfg(test)]
#[path = "tools_tests.rs"]
mod tests;
