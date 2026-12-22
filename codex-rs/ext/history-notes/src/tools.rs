//! Registers each typed request with its backend and preserves model-only media in tool outputs.

use crate::backend::Handle;
use crate::backend::Request;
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
use codex_extension_api::ExtensionData;
use codex_extension_api::FunctionCallError;
use codex_extension_api::ResponsesApiTool;
use codex_extension_api::ToolCall;
use codex_extension_api::ToolExecutor;
use codex_extension_api::ToolExecutorFuture;
use codex_extension_api::ToolName;
use codex_extension_api::ToolOutput;
use codex_extension_api::ToolPayload;
use codex_extension_api::ToolSpec;
use codex_extension_api::parse_tool_input_schema;
use codex_protocol::items::MemoActivity;
use codex_protocol::items::MemoRecord;
use codex_protocol::models::FunctionCallOutputBody;
use codex_protocol::models::FunctionCallOutputContentItem;
use codex_protocol::models::FunctionCallOutputPayload;
use codex_protocol::models::ImageReference;
use codex_protocol::models::ResponseInputItem;
use codex_protocol::openai_models::HistoryToolMessages;
use codex_protocol::openai_models::NotesToolMessages;
use codex_protocol::openai_models::ToolMessage;
use codex_tools::CodeModeToolResult;
use codex_tools::JsonToolOutput;
use codex_tools::ResponsesApiNamespace;
use codex_tools::ResponsesApiNamespaceTool;
use codex_tools::ToolExposure;
use codex_tools::ToolOutputSchema;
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
        $( $name:ident: $request:ty $( [parallel = $parallel:literal] )? ),+ $(,)?
    } ),+ $(,)?) => {
        $($(impl Request for $request {
            const NAMESPACE: Namespace = $namespace;
            const NAME: &'static str = stringify!($name);
            $(const PARALLEL: bool = $parallel;)?
        })+)+

        pub(crate) fn history_notes_tools<B>(
            backend: Option<&B>,
            step: Option<&ExtensionData>,
        ) -> Vec<Executor>
        where
            $($(B: Handle<$request>,)+)+
        {
            let Some(backend) = backend else { return Vec::new() };
            $(let $catalog = step.and_then(ExtensionData::get::<$messages>);)+
            vec![$($(Arc::new(HistoryNotesTool::<$request, B> {
                request: PhantomData,
                backend: backend.clone(),
                spec: tool_spec::<$request, <B as Handle<$request>>::Output>(
                    $catalog.as_deref().and_then(|messages| messages.namespace_description.as_deref()),
                    $catalog.as_deref().and_then(|messages| messages.$name.as_ref()),
                ),
            }) as Executor,)+)+]
        }
    };
}

register_tools! {
    history: HistoryToolMessages => HISTORY {
        list_windows: HistoryListWindows,
        list_items: HistoryListItems,
        read_item: HistoryReadItem,
        search_contents: HistorySearchContents,
    },
    notes: NotesToolMessages => NOTES {
        list_files_by_prefix: NotesListFilesByPrefix,
        read_file: NotesReadFile,
        search_contents: NotesSearchContents,
        append_to_file: NotesAppendToFile [parallel = false],
        write_file: NotesWriteFile [parallel = false],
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
fn tool_spec<R: Request, S: ToolResponse>(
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
        output_schema: S::output_schema(),
        defer_loading: None,
    };
    let mut tool = S::with_catalog_message(tool, message);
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
        R::PARALLEL
    }

    fn handle<'a>(&'a self, call: ToolCall<'a>) -> ToolExecutorFuture<'a> {
        Box::pin(async move {
            let input = parse_arguments(call.function_arguments()?)?;
            let response = self
                .backend
                .handle(call.truncation_policy, input)
                .await
                .map_err(FunctionCallError::RespondToModel)?;
            response.into_tool_output::<R>(&self.backend)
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

/// Supplies the advertised output schema and renders a backend response for the model.
pub(crate) trait ToolResponse {
    fn output_schema() -> Option<ToolOutputSchema> {
        None
    }

    fn with_catalog_message(
        tool: ResponsesApiTool,
        message: Option<&ToolMessage>,
    ) -> ResponsesApiTool {
        with_catalog_tool_message(tool, message)
    }

    fn into_tool_output<R: Request>(
        self,
        backend: &impl crate::backend::Backend,
    ) -> Result<Box<dyn ToolOutput>, FunctionCallError>;
}

impl ToolResponse for Value {
    fn into_tool_output<R: Request>(
        self,
        backend: &impl crate::backend::Backend,
    ) -> Result<Box<dyn ToolOutput>, FunctionCallError> {
        let mut output = HistoryNotesToolOutput::new(self)?;
        let (thread_id, agent) = backend.owner();
        if R::NAMESPACE.name == NOTES.name
            && let Some(file) = output.result["path"]
                .as_str()
                .and_then(|path| path.strip_prefix(agent.as_str()))
                .and_then(|suffix| suffix.strip_prefix("/notes/"))
        {
            let checkpoint = matches!(file, "checkpoint" | "checkpoint.md");
            let activity = match R::NAME {
                "write_file" if checkpoint => MemoActivity::CheckpointSaved,
                "append_to_file" if checkpoint => MemoActivity::CheckpointAppended,
                "write_file" | "append_to_file" => MemoActivity::NoteUpdated,
                "read_file"
                    if output.result["text"]
                        .as_str()
                        .is_some_and(|text| !text.is_empty()) =>
                {
                    if checkpoint {
                        MemoActivity::CheckpointRead
                    } else {
                        MemoActivity::NoteRead
                    }
                }
                _ => return Ok(Box::new(output)),
            };
            output.memo = Some(MemoRecord {
                thread_id,
                activity,
            });
        }
        Ok(Box::new(output))
    }
}

struct HistoryNotesToolOutput {
    memo: Option<MemoRecord>,
    result: Value,
    output: FunctionCallOutputPayload,
}

impl HistoryNotesToolOutput {
    fn new(mut result: Value) -> Result<Self, FunctionCallError> {
        // Separate attachments before serializing any text or retaining log output.
        let images = result.as_object_mut().and_then(|map| map.remove("images"));
        let mut output = FunctionCallOutputPayload::from_text(result.to_string());
        if let Some(images) = images {
            let invalid_image = || {
                FunctionCallError::RespondToModel(
                    "History backend returned invalid image content.".to_string(),
                )
            };
            let images = images.as_array().ok_or_else(invalid_image)?;
            let mut content = match output.body {
                FunctionCallOutputBody::Text(text) => {
                    vec![FunctionCallOutputContentItem::InputText { text }]
                }
                FunctionCallOutputBody::ContentItems(content) => content,
            };
            for image in images {
                let data = image
                    .get("data")
                    .and_then(Value::as_str)
                    .ok_or_else(invalid_image)?;
                let mime_type = image
                    .get("mime_type")
                    .and_then(Value::as_str)
                    .ok_or_else(invalid_image)?;
                let detail =
                    serde_json::from_value(image.get("detail").cloned().unwrap_or(Value::Null))
                        .map_err(|_| invalid_image())?;
                content.push(FunctionCallOutputContentItem::InputImage {
                    image: ImageReference::Inline {
                        image_url: Arc::from(format!("data:{mime_type};base64,{data}")),
                    },
                    detail,
                });
            }
            output = FunctionCallOutputPayload::from_content_items(content);
        }
        Ok(Self {
            result,
            output,
            memo: None,
        })
    }
}

impl ToolOutput for HistoryNotesToolOutput {
    fn memo_record(&self) -> Option<MemoRecord> {
        self.memo
    }

    fn log_output(&self) -> String {
        JsonToolOutput::new(self.result.clone()).log_output()
    }

    fn success_for_logging(&self) -> bool {
        true
    }

    fn to_response_item(&self, call_id: &str, _payload: &ToolPayload) -> ResponseInputItem {
        ResponseInputItem::FunctionCallOutput {
            call_id: call_id.to_string(),
            output: self.output.clone(),
        }
    }

    fn code_mode_result(&self, _payload: &ToolPayload) -> CodeModeToolResult {
        CodeModeToolResult::from(Value::String(
            "History tools are unavailable in code mode.".to_string(),
        ))
    }
}

#[cfg(test)]
#[path = "tools_tests.rs"]
mod tests;
