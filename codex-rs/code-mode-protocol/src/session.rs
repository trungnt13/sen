use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use serde::Deserialize;
use serde::Serialize;
use serde_json::Value as JsonValue;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use crate::CodeModeNestedToolCall;
use crate::ExecuteRequest;
use crate::RuntimeResponse;
use crate::SharedExecuteRequest;
use crate::TerminateRequest;
use crate::WaitOutcome;
use crate::WaitRequest;
use crate::encoded_json::is_plain_json;
use crate::grpc::ToolCallSucceeded;
use crate::grpc::ToolResultFormat;

pub type CodeModeSessionResultFuture<'a, T> =
    Pin<Box<dyn Future<Output = Result<T, String>> + Send + 'a>>;
pub type CodeModeSessionProviderFuture<'a> =
    CodeModeSessionResultFuture<'a, Arc<dyn CodeModeSession>>;
pub type ToolInvocationFuture<'a> = CodeModeSessionResultFuture<'a, CodeModeToolResult>;
pub type NotificationFuture<'a> = Pin<Box<dyn Future<Output = Result<(), String>> + Send + 'a>>;

/// A nested call's JSON value and how the runtime should treat it when printed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CodeModeToolResult {
    Json(JsonValue),
    McpCallToolResult(JsonValue),
    Encoded(EncodedToolResult),
}

/// Only from_wire constructs this after validating the received bytes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EncodedToolResult {
    bytes: Vec<u8>,
    format: ToolResultFormat,
}

impl CodeModeToolResult {
    /// Keep a received payload encoded when the next consumer is V8.
    pub fn from_wire(result: ToolCallSucceeded) -> serde_json::Result<Self> {
        let format = result.result_format();
        let bytes = result.output_json;
        // SEN v3 builds with preserve_order and arbitrary_precision. Keep the
        // normal Value decoder for private serde keys, including escaped keys,
        // whose meaning may differ from a literal JSON.parse.
        if matches!(
            option_env!("SEN_BUILD_VARIANT"),
            Some("x86-64-v3-pgo" | "pgo")
        ) && bytes.len() >= 4096
            && is_plain_json(&bytes)
        {
            return Ok(Self::Encoded(EncodedToolResult { bytes, format }));
        }
        let value = serde_json::from_slice(&bytes)?;
        Ok(match format {
            ToolResultFormat::JsonOrUnspecified => Self::Json(value),
            ToolResultFormat::McpCallToolResult => Self::McpCallToolResult(value),
        })
    }

    pub fn into_wire(self) -> serde_json::Result<ToolCallSucceeded> {
        let (output_json, format) = match self {
            Self::Json(value) => (
                serde_json::to_vec(&value)?,
                ToolResultFormat::JsonOrUnspecified,
            ),
            Self::McpCallToolResult(value) => (
                serde_json::to_vec(&value)?,
                ToolResultFormat::McpCallToolResult,
            ),
            Self::Encoded(result) => (result.bytes, result.format),
        };
        Ok(ToolCallSucceeded {
            output_json,
            result_format: format as i32,
        })
    }

    /// Returns the full script-visible value without its format tag.
    pub fn into_json(self) -> JsonValue {
        match self {
            Self::Json(value) | Self::McpCallToolResult(value) => value,
            Self::Encoded(result) => serde_json::from_slice(&result.bytes)
                .unwrap_or_else(|err| unreachable!("invalid validated tool result: {err}")),
        }
    }
}

impl From<JsonValue> for CodeModeToolResult {
    fn from(value: JsonValue) -> Self {
        Self::Json(value)
    }
}

/// Optional resource limits shared by every cell in one code-mode session.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CodeModeSessionCellExecutionLimits {
    pub max_yield_time_ms: Option<u64>,
    pub max_heap_size_bytes: Option<usize>,
}

/// The owner of the output budget for each exec or wait observation.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum CodeModeOutputTruncation {
    /// Return raw output; the caller applies its own budget and formatting.
    #[default]
    Client,
    /// The host applies the exec, wait, or terminate observation's budget before
    /// transmitting output (see `DEFAULT_MAX_OUTPUT_TOKENS_PER_EXEC_CALL`). Clients must not truncate
    /// it again or append the script error: status and error metadata remain separate.
    ///
    /// A complete observation keeps up to [`crate::host::BOUNDED_OUTPUT_MAX_BYTES`]
    /// of text, [`crate::host::BOUNDED_OUTPUT_MAX_IMAGE_BYTES`] of inline image URLs,
    /// and [`crate::host::BOUNDED_OUTPUT_MAX_AUDIO_BYTES`] of audio URLs, subject
    /// to a separate item limit. While these limits hold, formatting matches
    /// Core's client policy. On text overflow the collector keeps a prefix and a
    /// rolling tail. Each image or audio clip is admitted if it fits its remaining
    /// byte allowance. Eviction at the item limit can free space for later media.
    /// Media are indivisible. Bounded loss notices survive even a zero-token budget.
    Server,
}

/// Settings shared by every cell in one code-mode session.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CodeModeSessionOptions {
    pub cell_execution_limits: CodeModeSessionCellExecutionLimits,
    pub output_truncation: CodeModeOutputTruncation,
    /// Interval for idle gRPC heartbeats. Zero disables them.
    pub heartbeat_interval_s: u32,
}

#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
pub struct CellId(String);

impl CellId {
    pub fn new(value: String) -> Self {
        Self(value)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl AsRef<str> for CellId {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl fmt::Display for CellId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

pub struct StartedCell {
    pub cell_id: CellId,
    initial_response: CodeModeSessionResultFuture<'static, RuntimeResponse>,
}

impl StartedCell {
    pub fn new(cell_id: CellId, initial_response_rx: oneshot::Receiver<RuntimeResponse>) -> Self {
        Self::from_future(cell_id, async move {
            initial_response_rx
                .await
                .map_err(|_| "exec runtime ended unexpectedly".to_string())
        })
    }

    pub fn from_result_receiver(
        cell_id: CellId,
        initial_response_rx: oneshot::Receiver<Result<RuntimeResponse, String>>,
    ) -> Self {
        Self::from_future(cell_id, async move {
            initial_response_rx
                .await
                .map_err(|_| "exec runtime ended unexpectedly".to_string())?
        })
    }

    pub fn from_future(
        cell_id: CellId,
        initial_response: impl Future<Output = Result<RuntimeResponse, String>> + Send + 'static,
    ) -> Self {
        Self {
            cell_id,
            initial_response: Box::pin(initial_response),
        }
    }

    pub async fn initial_response(self) -> Result<RuntimeResponse, String> {
        self.initial_response.await
    }
}

/// Host callbacks owned by one code-mode execution.
///
/// The session retains the supplied delegate while starting and running the cell,
/// including across yields, and releases it through its existing close/cancel paths.
pub trait CodeModeSessionDelegate: Send + Sync {
    fn invoke_tool<'a>(
        &'a self,
        invocation: CodeModeNestedToolCall,
        cancellation_token: CancellationToken,
    ) -> ToolInvocationFuture<'a>;

    /// Receives validated JSON from a cell that can forward it without decoding.
    /// Existing in-process consumers still receive the same decoded tool input.
    fn invoke_tool_json<'a>(
        &'a self,
        invocation: CodeModeNestedToolCall<String>,
        cancellation_token: CancellationToken,
    ) -> ToolInvocationFuture<'a> {
        Box::pin(async move {
            let input = invocation
                .input
                .as_deref()
                .map(serde_json::from_str)
                .transpose()
                .map_err(|error| format!("invalid code-mode tool input: {error}"))?;
            self.invoke_tool(
                CodeModeNestedToolCall {
                    cell_id: invocation.cell_id,
                    runtime_tool_call_id: invocation.runtime_tool_call_id,
                    tool_name: invocation.tool_name,
                    tool_kind: invocation.tool_kind,
                    input,
                },
                cancellation_token,
            )
            .await
        })
    }

    fn notify<'a>(
        &'a self,
        call_id: String,
        cell_id: CellId,
        text: String,
        cancellation_token: CancellationToken,
    ) -> NotificationFuture<'a>;

    /// Releases delegate state associated with a cell after it reaches a terminal state.
    fn cell_closed(&self, cell_id: &CellId);
}

/// A session delegate for clients that do not expose nested tools or notifications.
pub struct NoopCodeModeSessionDelegate;

impl CodeModeSessionDelegate for NoopCodeModeSessionDelegate {
    fn invoke_tool<'a>(
        &'a self,
        _invocation: CodeModeNestedToolCall,
        cancellation_token: CancellationToken,
    ) -> ToolInvocationFuture<'a> {
        Box::pin(async move {
            cancellation_token.cancelled().await;
            Err("code mode nested tools are unavailable".to_string())
        })
    }

    fn notify<'a>(
        &'a self,
        _call_id: String,
        _cell_id: CellId,
        _text: String,
        _cancellation_token: CancellationToken,
    ) -> NotificationFuture<'a> {
        Box::pin(async { Ok(()) })
    }

    fn cell_closed(&self, _cell_id: &CellId) {}
}

/// A durable code-mode session owned by one Codex thread.
///
/// Cells executed in the same session share stored values. Separate sessions
/// must keep those values isolated. Implementations may execute cells
/// in-process or remotely.
pub trait CodeModeSession: Send + Sync {
    /// Identifies who applies output truncation for this session's responses.
    /// Providers must not change modes when reconnecting to a new host.
    fn output_truncation(&self) -> CodeModeOutputTruncation {
        CodeModeOutputTruncation::Client
    }

    /// Executes a cell, yielding its foreground observation if `preempt` is signaled.
    /// The cell continues running after its observation yields.
    fn execute<'a>(
        &'a self,
        request: ExecuteRequest,
        delegate: Arc<dyn CodeModeSessionDelegate>,
        preempt: Option<CancellationToken>,
    ) -> CodeModeSessionResultFuture<'a, StartedCell>;

    /// Executes with a shared catalog; providers without catalog reuse receive an owned copy.
    fn execute_shared<'a>(
        &'a self,
        request: SharedExecuteRequest,
        delegate: Arc<dyn CodeModeSessionDelegate>,
        preempt: Option<CancellationToken>,
    ) -> CodeModeSessionResultFuture<'a, StartedCell> {
        self.execute(
            ExecuteRequest {
                tool_call_id: request.tool_call_id,
                namespace_instructions: request.namespace_instructions,
                enabled_tools: request
                    .enabled_tools
                    .iter()
                    .map(|tool| tool.as_ref().clone())
                    .collect(),
                source: request.source,
                yield_time_ms: request.yield_time_ms,
                max_output_tokens: request.max_output_tokens,
            },
            delegate,
            preempt,
        )
    }

    /// Waits for a cell, yielding the observation if `preempt` is signaled while the cell continues.
    /// Server mode applies the request's output limit; Client mode ignores it.
    fn wait<'a>(
        &'a self,
        request: WaitRequest,
        preempt: Option<CancellationToken>,
    ) -> CodeModeSessionResultFuture<'a, WaitOutcome>;

    /// Terminates a cell, applying the request's limit to its final observation
    /// in Server mode; Client mode ignores the limit.
    fn terminate<'a>(
        &'a self,
        request: TerminateRequest,
    ) -> CodeModeSessionResultFuture<'a, WaitOutcome>;

    /// Stops execution without collecting a bounded result already buffered for wait.
    /// Returns whether that result is still available. Older implementations may discard it.
    fn stop_if_running(&self, cell_id: CellId) -> CodeModeSessionResultFuture<'_, bool> {
        Box::pin(async move {
            self.terminate(cell_id.into()).await?;
            Ok(false)
        })
    }

    fn shutdown<'a>(&'a self) -> CodeModeSessionResultFuture<'a, ()>;
}

/// Creates code-mode sessions for Codex threads.
///
/// Implementations may share a remote host process across all sessions created
/// by one provider.
pub trait CodeModeSessionProvider: Send + Sync {
    /// Reports whether this provider can execute code without starting its host.
    fn availability(&self) -> Result<(), String> {
        Ok(())
    }

    /// Observes a host without starting a session. Process-owned providers must
    /// not start or replace a host. Network providers may connect or reconnect
    /// according to their transport policy. Sampling failures and cancellation
    /// must not explicitly reset the shared execution connection.
    fn sample_process_metrics(
        &self,
    ) -> CodeModeSessionResultFuture<'_, crate::CodeModeProcessMetricsSample> {
        Box::pin(async { Ok(crate::CodeModeProcessMetricsSample::Unsupported) })
    }

    fn create_session(&self) -> CodeModeSessionProviderFuture<'_>;

    /// Returns the default options for callers that need to override one setting.
    fn default_session_options(&self) -> CodeModeSessionOptions {
        CodeModeSessionOptions::default()
    }

    /// Creates a session whose cells share the supplied execution limits.
    ///
    /// Existing providers remain compatible with unlimited sessions, but must
    /// explicitly implement this method before accepting non-default limits.
    fn create_session_with_limits<'a>(
        &'a self,
        limits: CodeModeSessionCellExecutionLimits,
    ) -> CodeModeSessionProviderFuture<'a> {
        if limits == CodeModeSessionCellExecutionLimits::default() {
            self.create_session()
        } else {
            Box::pin(async {
                Err("code-mode session provider does not support resource limits".to_string())
            })
        }
    }

    /// Requests output handling for one session, without changing other sessions
    /// created by this provider. Server mode requires host support.
    fn create_session_with_options<'a>(
        &'a self,
        options: CodeModeSessionOptions,
    ) -> CodeModeSessionProviderFuture<'a> {
        match options.output_truncation {
            CodeModeOutputTruncation::Client => {
                self.create_session_with_limits(options.cell_execution_limits)
            }
            CodeModeOutputTruncation::Server => Box::pin(async {
                Err(
                    "code-mode session provider does not support server output truncation"
                        .to_string(),
                )
            }),
        }
    }
}

#[cfg(test)]
#[path = "session_tests.rs"]
mod tests;
