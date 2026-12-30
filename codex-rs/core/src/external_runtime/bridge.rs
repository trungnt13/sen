//! Session-local JSON transport for canonical SEN tools and native child communication.

use std::sync::Arc;
use std::sync::OnceLock;
use std::sync::Weak;
use std::time::Duration;

use anyhow::Context;
use anyhow::bail;
use axum::Json;
use axum::Router;
use axum::body::HttpBody;
use axum::body::to_bytes;
use axum::extract::Request;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::response::Response;
use axum::routing::post;
use codex_protocol::models::FunctionCallOutputBody;
use codex_protocol::models::FunctionCallOutputContentItem;
use codex_protocol::models::FunctionCallOutputPayload;
use codex_protocol::models::ImageReference;
use codex_protocol::models::ResponseItem;
use codex_protocol::openai_models::NativeRuntime;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::WarningEvent;
use codex_tools::ResponsesApiNamespaceTool;
use codex_tools::ToolName;
use codex_tools::ToolSpec;
use serde_json::Value;
use serde_json::json;
use tokio::net::TcpListener;
use tokio::sync::Mutex;
use tokio::sync::Semaphore;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::cursor_mail::Delivery;
use crate::context::ContextualUserFragment;
use crate::context::TokenBudgetReminder;
use crate::session::session::Session;
use crate::session::step_context::StepContext;
use crate::tools::code_mode::AgySteerReminder;
use crate::tools::code_mode::ParkedCellCleanup;
use crate::tools::context::ToolPayload;
use crate::tools::parallel::ToolCallRuntime;
use crate::tools::router::ToolCall;
use crate::turn_diff_tracker::TurnDiffTracker;

#[path = "bridge_mcp.rs"]
mod mcp;

const MAX_REQUEST_BYTES: usize = 1024 * 1024;
// Claude can echo text in both message content and structured tool output.
// Keep room for both copies and their envelope without using the full frame budget.
const MAX_CLAUDE_TEXT_RESULT_BYTES: u64 = 480 * 1024;
// Reserve native metadata space below the 32 MiB image frame limit.
const MAX_IMAGE_RESULT_BYTES: usize = 31 * 1024 * 1024;
/// Concurrent HTTP requests admitted; their tool calls run one at a time per turn.
const ADMITTED_REQUESTS: u32 = 8;
/// Allowance beyond queued canonical waits for dispatch and result conversion.
const TOOL_TIMEOUT_MARGIN: Duration = Duration::from_secs(/*secs*/ 30);
// Limit contention separately from the native tool deadline.
const AGY_ADMISSION_TIMEOUT: Duration = Duration::from_secs(/*secs*/ 5);
const AGY_ADMISSION_TIMEOUT_MESSAGE: &str = "No SEN tool was dispatched: the bridge is busy. Retry this call once the previous SEN tool has returned.";

pub(super) struct ExternalMessageBridge {
    state: Arc<BridgeState>,
    session: OnceLock<Weak<Session>>,
    stop: CancellationToken,
    server: Option<JoinHandle<std::io::Result<()>>>,
    directory: tempfile::TempDir,
}

struct BridgeState {
    runtime: NativeRuntime,
    ready: tokio::sync::watch::Sender<bool>,
    authority: String,
    token: String,
    turn: Mutex<Option<Arc<BridgeTurn>>>,
    requests: Semaphore,
    stop: CancellationToken,
    message_tools: Mutex<Option<Vec<MessageTool>>>,
}

pub(super) struct BridgeTurn {
    runtime: NativeRuntime,
    session: Weak<Session>,
    stop: CancellationToken,
    step: Arc<StepContext>,
    cancel: CancellationToken,
    parent_cancel: CancellationToken,
    execution: Arc<Semaphore>,
    tracker: crate::tools::context::SharedTurnDiffTracker,
    worker: Arc<Mutex<Option<crate::tools::code_mode::CodeModeDispatchWorker>>>,
}

#[derive(Clone, PartialEq)]
struct MessageTool {
    name: ToolName,
    spec: Value,
    custom: bool,
}

impl MessageTool {
    fn is_code_mode(&self) -> bool {
        self.name.namespace.is_none()
            && matches!(
                self.name.name.as_str(),
                codex_code_mode::PUBLIC_TOOL_NAME | codex_code_mode::WAIT_TOOL_NAME
            )
    }
}

impl ExternalMessageBridge {
    #[tracing::instrument(level = "trace", skip_all, err)]
    pub(super) async fn start(max_wait: Duration, runtime: NativeRuntime) -> anyhow::Result<Self> {
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?;
        let authority = listener.local_addr()?.to_string();
        let stop = CancellationToken::new();
        let mut directory_builder = tempfile::Builder::new();
        directory_builder.prefix("sen-native-tools-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            directory_builder.permissions(std::fs::Permissions::from_mode(0o700));
        }
        let directory = directory_builder.tempdir()?;
        let state = Arc::new(BridgeState {
            runtime,
            ready: tokio::sync::watch::channel(/*init*/ false).0,
            authority,
            token: Uuid::new_v4().to_string(),
            turn: Mutex::new(/*t*/ None),
            requests: Semaphore::new(ADMITTED_REQUESTS as usize),
            stop: stop.clone(),
            message_tools: Mutex::new(/*t*/ None),
        });
        let app = if runtime == NativeRuntime::Agy {
            Router::new().route("/mcp", post(serve_json))
        } else {
            Router::new()
                .route("/attest", post(serve_json))
                .route("/tools", post(serve_json))
                .route("/call", post(serve_json))
        }
        .with_state(Arc::clone(&state));
        if runtime != NativeRuntime::Agy {
            let descriptor = json!({"url":format!("http://{}",state.authority), "token":state.token,
                "unboundedCalls":true,
                "timeoutMs":u64::try_from(max_wait.saturating_mul(ADMITTED_REQUESTS).saturating_add(TOOL_TIMEOUT_MARGIN).as_millis()).unwrap_or(u64::MAX)});
            use std::io::Write;
            let mut file = std::fs::OpenOptions::new();
            file.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                file.mode(0o600);
            }
            file.open(directory.path().join("descriptor.json"))?
                .write_all(&serde_json::to_vec(&descriptor)?)?;
        }
        if runtime == NativeRuntime::ClaudeCode {
            std::fs::create_dir(directory.path().join(".claude-plugin"))?;
            std::fs::create_dir(directory.path().join("hooks"))?;
            std::fs::write(
                directory.path().join(".claude-plugin/plugin.json"),
                r#"{"name":"tools","version":"1.0.0"}"#,
            )?;
            std::fs::write(
                directory.path().join("hooks/hooks.json"),
                r#"{"modules":["./register.js"]}"#,
            )?;
            std::fs::write(
                directory.path().join("hooks/register.js"),
                include_str!("../../assets/native-tools/register.js"),
            )?;
        }
        let shutdown = stop.clone();
        let server = tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(shutdown.cancelled_owned())
                .await
        });
        Ok(Self {
            state,
            session: OnceLock::new(),
            stop,
            server: Some(server),
            directory,
        })
    }

    #[tracing::instrument(level = "trace", skip_all, err)]
    pub(super) async fn wait_ready(&self) -> anyhow::Result<()> {
        let mut ready = self.state.ready.subscribe();
        tokio::time::timeout(
            Duration::from_secs(/*secs*/ 10),
            ready.wait_for(|ready| *ready),
        )
        .await
        .context("Claude did not start the SEN tool bridge")?
        .context("Claude startup channel closed")?;
        Ok(())
    }

    pub(super) fn directory(&self) -> &std::path::Path {
        self.directory.path()
    }

    pub(super) fn agy_mcp_config(&self) -> Value {
        json!({"mcpServers": {"tools": {
            "serverUrl": format!("http://{}/mcp", self.state.authority),
            "headers": {"Authorization": format!("Bearer {}", self.state.token)},
            "timeoutSeconds": super::AGY_MCP_TIMEOUT_SECONDS,
            "enabledTools": mcp::BRIDGE_TOOLS,
            "tools": {"exec": {"eager": true}, "wait": {"eager": true}, "direct_tool": {"eager": true}}
        }}})
    }

    #[tracing::instrument(level = "trace", skip_all, err)]
    pub(super) async fn publish_tools(&self, step: &StepContext) -> anyhow::Result<()> {
        if self.stop.is_cancelled() {
            bail!("Native messaging bridge is stopped");
        }
        let mut message_tools = bridge_tools(step.tool_router.model_visible_specs().as_ref())?;
        message_tools.retain(MessageTool::is_code_mode);
        let direct_tool_description = "Call {} for direct-only schemas. When available, call new_context here with {} arguments. Use exec for memo and recall (e.g. text(await tools.memo__read_file({path}))).";
        message_tools.push(MessageTool {
                name: ToolName::plain("direct_tool"), custom: false,
                spec: json!({"name":"direct_tool","description":direct_tool_description,"inputSchema":{"type":"object","properties":{"name":{"type":"string","description":"Omit to discover the current catalog; otherwise use an exact listed direct-tool name."},"arguments":{"type":"object","description":"Arguments matching the selected direct tool schema."}},"additionalProperties":false}}),
            });
        {
            let mut original = self.state.message_tools.lock().await;
            if self.state.runtime == NativeRuntime::Agy {
                anyhow::ensure!(
                    message_tools.len() == mcp::BRIDGE_TOOLS.len()
                        && mcp::BRIDGE_TOOLS
                            .iter()
                            .all(|name| message_tools.iter().any(|tool| tool.name.name == *name))
                        && original
                            .as_ref()
                            .is_none_or(|tools| *tools == message_tools),
                    "Antigravity startup tools changed"
                );
            }
            *original = Some(message_tools);
        }
        Ok(())
    }

    #[tracing::instrument(level = "trace", skip_all, err)]
    pub(super) async fn set_turn(
        &self,
        session: Arc<Session>,
        step: Arc<StepContext>,
        cancel: CancellationToken,
    ) -> anyhow::Result<()> {
        // Refresh the inventory when reusing a Claude bridge.
        if self.state.runtime == NativeRuntime::ClaudeCode {
            self.publish_tools(&step).await?;
        }
        let mut turn = self.state.turn.lock().await;
        if turn.is_some() {
            bail!("Native messaging bridge already has an active turn");
        }
        let code_mode = &session.services.code_mode_service;
        let mut previous = session.external_runtime.rollover.load_full();
        if let Some(prior) = &previous
            && (!prior.step.turn.same_execution(&step.turn)
                || !step.tool_router.requires_code_mode_worker()
                || !code_mode.can_continue_native_cells(&step))
        {
            // A grant can change while a nested call finishes. Retire the cells,
            // not the already-installed replacement conversation.
            finish_rollover(&session, CellEnd::Stop).await?;
            previous = None;
        }
        let (tracker, worker) = if let Some(previous) = previous {
            if cancel.is_cancelled() {
                return Err(super::ConfirmedInterrupt.into());
            }
            code_mode.resume_native_cells();
            (Arc::clone(&previous.tracker), Arc::clone(&previous.worker))
        } else {
            let tracker = Arc::new(Mutex::new(TurnDiffTracker::new()));
            let worker = session.services.code_mode_service.start_turn_worker(
                &session,
                Arc::clone(&step),
                Arc::clone(&tracker),
            );
            (tracker, Arc::new(Mutex::new(worker)))
        };
        self.session.get_or_init(|| Arc::downgrade(&session));
        *turn = Some(Arc::new(BridgeTurn {
            runtime: self.state.runtime,
            session: Arc::downgrade(&session),
            stop: self.stop.clone(),
            step,
            cancel: cancel.child_token(),
            parent_cancel: cancel,
            execution: Arc::new(Semaphore::new(/*permits*/ 1)),
            tracker,
            worker,
        }));
        Ok(())
    }

    #[tracing::instrument(level = "trace", skip_all, err)]
    pub(super) async fn record_prompt_reminder(
        &self,
        session: &Session,
        reminder: TokenBudgetReminder,
    ) -> anyhow::Result<()> {
        let turn = self
            .state
            .turn
            .lock()
            .await
            .clone()
            .context("missing native tool turn")?;
        // A late callback must finish its call/output pair before this record is added.
        let _execution = turn.execution.acquire().await?;
        session
            .record_conversation_items(
                &turn.step.turn,
                &turn.step.settings.model_info,
                &[ContextualUserFragment::into(reminder)],
            )
            .await;
        Ok(())
    }

    #[tracing::instrument(level = "trace", skip_all, err)]
    pub(super) async fn clear_turn(
        &self,
        outcome: Option<&codex_external_runtime::ExternalTurnOutcome>,
        launch_window: Option<i64>,
    ) -> anyhow::Result<()> {
        let retry_requires_drain = matches!(
            self.state.runtime,
            NativeRuntime::CursorAgent | NativeRuntime::Agy
        );
        let (turn, retained_slot) = {
            let mut slot = self.state.turn.lock().await;
            if retry_requires_drain {
                // Keep the cancelled turn reachable if forced interruption drops the drain.
                (slot.clone(), Some(slot))
            } else {
                (slot.take(), None)
            }
        };
        if let Some(turn) = turn {
            let retain = outcome
                .is_some_and(|outcome| !outcome.interrupted && outcome.failure.is_none())
                && !turn.cancel.is_cancelled();
            turn.cancel.cancel();
            // No provider callback can enter after this point. Drain admitted calls
            // before deciding whether the SEN execution will continue.
            let cleanup = async {
                let _permit = turn.execution.acquire().await?;
                let session = turn
                    .session
                    .upgrade()
                    .context("SEN thread stopped during cleanup")?;
                let code_mode = &session.services.code_mode_service;
                let retain = retain && !turn.parent_cancel.is_cancelled();
                // Do not park an ineligible result across a pending reset: it
                // would block rotation before the next prompt.
                let active = retain && code_mode.has_active_cells();
                let rollover = turn.step.turn.reset_pending()
                    || (active
                        && session
                            .queued_rollover_due(
                                &turn.step,
                                self.state.runtime,
                                outcome.and_then(|outcome| outcome.result.as_ref()),
                                launch_window,
                            )
                            .await);
                if active
                    && rollover
                    && turn.step.tool_router.requires_code_mode_worker()
                    && code_mode.can_continue_native_cells(&turn.step)
                {
                    code_mode.pause_native_cells();
                    session
                        .external_runtime
                        .rollover
                        .store(Some(Arc::clone(&turn)));
                    return Ok(());
                }
                let end = if retain && !rollover {
                    CellEnd::Complete
                } else {
                    CellEnd::Stop
                };
                turn.finish_cells(&session, end).await
            };
            let result = turn.drain(cleanup).await;
            if let Some(mut slot) = retained_slot {
                *slot = None;
            }
            result?;
            if let Some(session) = turn.session.upgrade() {
                session
                    .external_runtime
                    .queued_input_count
                    .store(/*val*/ 0, std::sync::atomic::Ordering::SeqCst);
            }
        }
        Ok(())
    }

    #[tracing::instrument(level = "trace", skip_all, err)]
    pub(super) async fn shutdown(&mut self) -> anyhow::Result<()> {
        let drained = self
            .clear_turn(/*outcome*/ None, /*launch_window*/ None)
            .await;
        self.stop.cancel();
        let discarded = if let Some(session) = self.session.get().and_then(Weak::upgrade) {
            tokio::time::timeout(
                Duration::from_secs(/*secs*/ 5),
                session
                    .services
                    .code_mode_service
                    .discard_parked_cells(ParkedCellCleanup::StoppedBridge),
            )
            .await
            .context("Discarding closed bridge Code Mode cells exceeded 5 seconds")
            .and_then(|result| result.map(|_| ()).map_err(anyhow::Error::msg))
        } else {
            Ok(())
        };
        if let Some(mut server) = self.server.take() {
            match tokio::time::timeout(Duration::from_secs(/*secs*/ 5), &mut server).await {
                Ok(result) => result.context("Native messaging HTTP task failed")??,
                Err(_) => {
                    server.abort();
                    bail!("Native messaging HTTP shutdown exceeded 5 seconds");
                }
            }
        }
        drained.and(discarded)
    }
}

pub(super) enum CellEnd {
    Complete,
    Stop,
}

#[tracing::instrument(level = "trace", skip_all, err)]
pub(super) async fn finish_rollover(session: &Session, end: CellEnd) -> anyhow::Result<()> {
    if let Some(previous) = session.external_runtime.rollover.load_full() {
        previous.drain(previous.finish_cells(session, end)).await?;
    }
    Ok(())
}

impl BridgeTurn {
    #[tracing::instrument(level = "trace", skip_all, err)]
    async fn drain(&self, cleanup: impl Future<Output = anyhow::Result<()>>) -> anyhow::Result<()> {
        // A retry must not start while the previous callbacks still own the turn.
        let result = match self.runtime {
            NativeRuntime::CursorAgent | NativeRuntime::Agy => cleanup.await,
            NativeRuntime::ClaudeCode => {
                tokio::time::timeout(Duration::from_secs(/*secs*/ 5), cleanup)
                    .await
                    .context("Native tool cleanup exceeded 5 seconds; bridge cannot be reused")
                    .and_then(std::convert::identity)
            }
        };
        result.inspect_err(|_| {
            self.stop.cancel();
            if let Some(session) = self.session.upgrade() {
                session.external_runtime.rollover.store(None);
                session.services.code_mode_service.revoke_native_cells();
            }
        })
    }

    #[tracing::instrument(level = "trace", skip_all, err)]
    async fn finish_cells(&self, session: &Session, end: CellEnd) -> anyhow::Result<()> {
        let mut worker = self.worker.lock().await;
        let Some(active) = worker.as_mut() else {
            return Ok(());
        };
        let code_mode = &session.services.code_mode_service;
        let turn = &self.step.turn;
        let retain = matches!(end, CellEnd::Complete)
            && !self.stop.is_cancelled()
            && !self.parent_cancel.is_cancelled();
        let cells = if retain {
            code_mode
                .finish_native_cells(self.stop.clone(), session.current_window_id().await)
                .await
        } else {
            code_mode.drain_active_cells().await.map(|()| None)
        };
        let drained = active.drain().await;
        *worker = None;
        session.external_runtime.rollover.store(None);
        drained.map_err(anyhow::Error::msg)?;
        let warning = cells.map_err(anyhow::Error::msg)?;
        if retain && (self.parent_cancel.is_cancelled() || turn.reset_pending()) {
            code_mode
                .drain_active_cells()
                .await
                .map_err(anyhow::Error::msg)?;
        } else if let Some(mut message) = warning {
            if code_mode
                .discard_parked_cells(ParkedCellCleanup::AdditionalGrants)
                .await
                .map_err(anyhow::Error::msg)?
            {
                message = "The native response ended with uncollected Code Mode cells. Completions with newly granted permissions and unobserved partial output from stopped scripts were discarded.".to_string();
            }
            session
                .send_event(turn, EventMsg::Warning(WarningEvent { message }))
                .await;
        }
        Ok(())
    }
}

impl Drop for ExternalMessageBridge {
    fn drop(&mut self) {
        self.stop.cancel();
        if let Ok(mut turn) = self.state.turn.try_lock()
            && let Some(turn) = turn.take()
        {
            turn.cancel.cancel();
        }
        // Graceful shutdown owns connection draining; aborting the accept loop here
        // would detach HTTP tasks that still hold execution authority.
    }
}

#[tracing::instrument(level = "trace", skip_all)]
async fn serve_json(State(state): State<Arc<BridgeState>>, request: Request) -> Response {
    let Ok(_request_slot) = state.requests.try_acquire() else {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    };
    if state.stop.is_cancelled() {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    let request_path = request.uri().path().to_owned();
    let headers = request.headers();
    if headers.get("host").and_then(|v| v.to_str().ok()) != Some(state.authority.as_str())
        || headers.get("authorization").and_then(|v| v.to_str().ok())
            != Some(format!("Bearer {}", state.token).as_str())
        || headers.contains_key("origin")
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    if headers
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .is_none_or(|v| v.split(';').next() != Some("application/json"))
    {
        return StatusCode::UNSUPPORTED_MEDIA_TYPE.into_response();
    }
    let bytes = match tokio::time::timeout(
        Duration::from_secs(/*secs*/ 10),
        to_bytes(request.into_body(), MAX_REQUEST_BYTES),
    )
    .await
    {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(_)) => return StatusCode::PAYLOAD_TOO_LARGE.into_response(),
        Err(_) => return StatusCode::REQUEST_TIMEOUT.into_response(),
    };
    let path = request_path;
    if path == "/mcp" {
        return mcp::serve_request(&state, &bytes).await;
    }
    if path == "/tools" {
        return Json(tool_inventory(&state).await).into_response();
    }
    let Ok(params) = serde_json::from_slice::<Value>(&bytes) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    if path == "/attest" {
        state.ready.send_replace(true);
        return Json(json!({"isError":false,"ready":true})).into_response();
    }
    dispatch_tool(&state, params).await
}

#[tracing::instrument(level = "trace", skip_all)]
async fn tool_inventory(state: &BridgeState) -> Value {
    let tools = state.message_tools.lock().await;
    json!({"tools": tools.as_deref().unwrap_or_default().iter().map(|tool| &tool.spec).collect::<Vec<_>>()})
}

#[tracing::instrument(level = "trace", skip_all)]
async fn dispatch_tool(state: &BridgeState, params: Value) -> Response {
    let turn = if state.runtime == NativeRuntime::Agy {
        // Cleanup can hold the slot while draining active calls.
        let Ok(slot) = state.turn.try_lock() else {
            return Json(json!({"isError":true,"content":[{"type":"text","text":AGY_ADMISSION_TIMEOUT_MESSAGE}]})).into_response();
        };
        slot.clone()
    } else {
        state.turn.lock().await.clone()
    };
    let Some(turn) = turn else {
        return (StatusCode::CONFLICT, "No active SEN turn").into_response();
    };
    if turn.cancel.is_cancelled() {
        return (StatusCode::CONFLICT, "SEN turn cancelled").into_response();
    }
    // Calls survive client disconnect until SEN cancels or drains the active turn.
    // A detached call must not take new input for an abandoned HTTP response.
    let disconnected = turn.cancel.child_token();
    let _request = disconnected.clone().drop_guard();
    let call = invoke_message_tool(turn, params, state.runtime, disconnected);
    match tokio::spawn(call)
        .await
        .unwrap_or_else(|error| Err(error.into()))
    {
        Ok(response) => response,
        Err(error) => {
            let result =
                json!({"isError":true,"content":[{"type":"text","text":error.to_string()}]});
            bounded_tool_response(&result).map(|(response, _)| response).unwrap_or_else(|error| {
                Json(json!({"isError":true,"content":[{"type":"text","text":error.to_string()}]}))
                    .into_response()
            })
        }
    }
}

fn bounded_tool_response(result: &Value) -> anyhow::Result<(Response, u64)> {
    let has_image = result["content"]
        .as_array()
        .is_some_and(|content| content.iter().any(|item| item["type"] == "image"));
    let limit = if has_image {
        MAX_IMAGE_RESULT_BYTES as u64
    } else {
        MAX_CLAUDE_TEXT_RESULT_BYTES
    };
    let response = Json(result).into_response();
    let remaining = response
        .body()
        .size_hint()
        .upper()
        .and_then(|size| limit.checked_sub(size))
        .context("Native tool result exceeds the transport budget")?;
    Ok((response, remaining))
}

fn bridge_tools(specs: &[ToolSpec]) -> anyhow::Result<Vec<MessageTool>> {
    let mut tools = Vec::new();
    // Borrow the effective specs. Do not deep-clone every schema into a second
    // flattened registry for each native call.
    let mut add = |namespace: Option<&str>,
                   name: &str,
                   description: &str,
                   parameters: Option<&codex_tools::JsonSchema>|
     -> anyhow::Result<()> {
        let wire_name = namespace.map_or_else(
            || name.to_owned(),
            |namespace| format!("{namespace}__{name}"),
        );
        let input = match parameters {
            Some(schema) => serde_json::to_value(schema)?,
            None if wire_name == codex_code_mode::PUBLIC_TOOL_NAME => json!({
                "type": "object",
                "properties": {
                    "input": {"type": "string"},
                    "yield_time_ms": {
                        "type": "integer",
                        "minimum": 0,
                        "description": "Longest wait for the whole script, including its nested waits. Returns as soon as the script finishes. If time runs out, the script keeps running and the result has a cell ID for wait.",
                    },
                },
                "required": ["input", "yield_time_ms"],
                "additionalProperties": false,
            }),
            None => {
                json!({"type":"object","properties":{"input":{"type":"string"}},"required":["input"],"additionalProperties":false})
            }
        };
        let mut spec = json!({"name":wire_name,"description":description});
        spec["inputSchema"] = input;
        tools.push(MessageTool {
            name: ToolName::new(namespace.map(str::to_owned), name.to_owned()),
            custom: parameters.is_none(),
            spec,
        });
        Ok(())
    };
    for spec in specs {
        match spec {
            ToolSpec::Namespace(namespace) => {
                let ns = Some(namespace.name.as_str());
                for member in &namespace.tools {
                    match member {
                        ResponsesApiNamespaceTool::Function(t) => {
                            add(ns, &t.name, &t.description, Some(&t.parameters))?
                        }
                        ResponsesApiNamespaceTool::Custom(t) => {
                            add(ns, &t.name, &t.description, None)?
                        }
                    }
                }
            }
            ToolSpec::Function(t) => add(None, &t.name, &t.description, Some(&t.parameters))?,
            ToolSpec::Freeform(t) => add(None, &t.name, &t.description, None)?,
            ToolSpec::ToolSearch { .. } | ToolSpec::WebSearch { .. } => {}
        }
    }
    anyhow::ensure!(
        tools
            .iter()
            .any(|tool| tool.is_code_mode() && tool.name.name == codex_code_mode::PUBLIC_TOOL_NAME),
        "Native runtimes require SEN Code Mode tools"
    );
    Ok(tools)
}

#[tracing::instrument(level = "trace", skip_all, err)]
async fn invoke_message_tool(
    turn: Arc<BridgeTurn>,
    mut params: Value,
    native_runtime: NativeRuntime,
    disconnected: CancellationToken,
) -> anyhow::Result<Response> {
    let _execution = tokio::select! {
        _ = tokio::time::sleep(AGY_ADMISSION_TIMEOUT), if native_runtime == NativeRuntime::Agy => {
            bail!(AGY_ADMISSION_TIMEOUT_MESSAGE);
        }
        permit = turn.execution.acquire() => permit?,
        _ = turn.cancel.cancelled() => bail!("SEN turn cancelled"),
        _ = turn.stop.cancelled() => bail!("SEN bridge stopped"),
    };
    if turn.cancel.is_cancelled() || turn.stop.is_cancelled() {
        bail!("SEN turn cancelled");
    }
    if turn.step.turn.reset_pending() {
        bail!("Context reset queued; end this response now. No tool was dispatched.");
    }
    let session = turn.session.upgrade().context("SEN thread stopped")?;
    if native_runtime == NativeRuntime::CursorAgent
        && let Some(sample) = params.get("sample")
    {
        super::cursor::publish_sample(&session, &turn.step.turn, sample).await;
    }
    // Yielded cells keep this step across bridge replacement. Direct dispatch
    // below still uses the shorter-lived bridge token.
    let step = session
        .capture_step_context(Arc::clone(&turn.step.turn), &turn.parent_cancel)
        .await?;
    let tools = bridge_tools(step.tool_router.model_visible_specs().as_ref())?;
    let mut name = params
        .get("name")
        .and_then(Value::as_str)
        .context("Missing tool name")?
        .to_owned();
    let prefix = match native_runtime {
        NativeRuntime::ClaudeCode => "claude",
        NativeRuntime::CursorAgent => "cursor",
        NativeRuntime::Agy => "agy",
    };
    if name == "direct_tool" {
        let direct = tools.iter().filter(|tool| !tool.is_code_mode());
        let arguments = &params["arguments"];
        let local_result = match arguments["name"].as_str().filter(|name| !name.is_empty()) {
            None => {
                let catalog = json!({
                    "tools": direct.map(|tool| {
                        let schema = &tool.spec["inputSchema"];
                        let arguments = codex_code_mode::render_json_schema_to_typescript(schema);
                        if arguments == "unknown" {
                            return tool.spec.clone();
                        }
                        json!({"name": tool.spec["name"], "description": tool.spec["description"], "arguments": arguments})
                    }).collect::<Vec<_>>(),
                });
                Some((serde_json::to_string(&catalog)?, true))
            }
            Some(selected) if direct.into_iter().any(|tool| tool.spec["name"] == selected) => {
                name = selected.to_owned();
                params = json!({"arguments":arguments.get("arguments").cloned().unwrap_or_else(|| json!({}))});
                None
            }
            Some(_) => Some(("No tool was dispatched: this name is not a current direct tool. Call direct_tool with {} to discover current direct-tool names and schemas. ALL_TOOLS and tool_search cover only tools nested inside Code Mode exec.".to_owned(), false)),
        };
        if let Some((mut text, mut success)) = local_result {
            let to_response = |text: &str, success: bool| {
                let body = json!({"isError":!success,"notDispatched":!success,"content":[{"type":"text","text":text}]});
                bounded_tool_response(&body).map(|response| (body, response))
            };
            let (body, response) = match to_response(&text, success) {
                Ok(response) => response,
                Err(error) => {
                    text = format!("No tool was dispatched: {error}");
                    success = false;
                    to_response(&text, success)?
                }
            };
            let call_id = format!("{prefix}-{}", Uuid::new_v4());
            let items = [
                ResponseItem::FunctionCall {
                    status: None,
                    encrypted_content: None,
                    id: None,
                    name,
                    namespace: None,
                    arguments: params["arguments"].to_string(),
                    encrypted_function_args: None,
                    call_id: call_id.clone(),
                    internal_chat_message_metadata_passthrough: None,
                },
                ResponseItem::FunctionCallOutput {
                    id: None,
                    call_id: Some(call_id),
                    name: None,
                    namespace: None,
                    output: FunctionCallOutputPayload {
                        body: FunctionCallOutputBody::Text(text),
                        success: Some(success),
                    },
                    internal_chat_message_metadata_passthrough: None,
                },
            ];
            session
                .record_conversation_items(&step.turn, &step.settings.model_info, &items)
                .await;
            return deliver_response(
                &turn,
                &session,
                native_runtime,
                disconnected,
                body,
                response,
                /*agy_steer_reminder*/ None,
            )
            .await;
        }
    }
    let tool = tools
        .iter()
        .find(|tool| tool.spec["name"] == name)
        .context("Only exposed SEN tools are allowed")?;
    let arguments = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));
    if !arguments.is_object() {
        bail!("Tool arguments must be an object");
    }
    let call_id = format!("{prefix}-{}", Uuid::new_v4());
    let arguments = arguments.to_string();
    let custom = tool
        .custom
        .then(|| {
            let input = params["arguments"]["input"]
                .as_str()
                .context("Freeform tool requires an input string")?;
            // Record the limit in the pragma that Code Mode and saved history already use.
            let pragma = codex_code_mode::CODE_MODE_PRAGMA_PREFIX;
            anyhow::Ok(match params["arguments"]["yield_time_ms"].as_u64() {
                Some(ms) if tool.is_code_mode() && !input.trim_start().starts_with(pragma) => {
                    format!("{pragma} {{\"yield_time_ms\":{ms}}}\n{input}")
                }
                _ => input.to_owned(),
            })
        })
        .transpose()?;
    let payload = match &custom {
        Some(input) => ToolPayload::Custom {
            input: input.clone(),
        },
        None => ToolPayload::Function {
            arguments: arguments.clone(),
        },
    };
    let item = if let Some(input) = custom {
        ResponseItem::CustomToolCall {
            encrypted_content: None,
            status: None,
            id: None,
            name: tool.name.name.clone(),
            namespace: tool.name.namespace.clone(),
            input,
            call_id: call_id.clone(),
            internal_chat_message_metadata_passthrough: None,
        }
    } else {
        ResponseItem::FunctionCall {
            encrypted_content: None,
            status: None,
            id: None,
            name: tool.name.name.clone(),
            namespace: tool.name.namespace.clone(),
            arguments,
            encrypted_function_args: None,
            call_id: call_id.clone(),
            internal_chat_message_metadata_passthrough: None,
        }
    };
    session
        .record_conversation_items(
            &step.turn,
            &step.settings.model_info,
            std::slice::from_ref(&item),
        )
        .await;
    let call = ToolCall {
        tool_name: tool.name.clone(),
        call_id: call_id.into(),
        payload,
        encrypted_function_args: None,
        native_call: Some(Arc::new(item)),
    };
    let _input_watch = if native_runtime == NativeRuntime::Agy
        && let Some(preempt) = &step.preempt
    {
        session.watch_user_input(&step.turn, preempt.clone()).await
    } else {
        None
    };
    let runtime = ToolCallRuntime::new(
        Arc::clone(&session),
        Arc::clone(&step),
        Arc::clone(&turn.tracker),
    );
    let dispatch = runtime.handle_tool_call(call, turn.cancel.child_token());
    tokio::pin!(dispatch);
    // Claude reads queued input only after a tool result. Yield once SEN has submitted
    // it, not on enqueue: input held for the next turn must not cut short every call.
    let mut claude_preempt = step
        .preempt
        .as_ref()
        .filter(|_| native_runtime == NativeRuntime::ClaudeCode);
    let mut activity = session.input_queue.subscribe_activity();
    let mut output = loop {
        tokio::select! {
            biased;
            _ = turn.stop.cancelled() => {
                turn.cancel.cancel();
                break dispatch.await?;
            }
            _ = async {
                while session
                    .external_runtime
                    .queued_input_count
                    .load(std::sync::atomic::Ordering::SeqCst)
                    == 0
                {
                    if activity.changed().await.is_err() {
                        std::future::pending::<()>().await;
                    }
                }
            }, if claude_preempt.is_some() => {
                if let Some(preempt) = claude_preempt.take() {
                    preempt.cancel();
                }
            }
            result = &mut dispatch => break result?,
        }
    };
    let agy_steer_reminder = step.extension_data.remove::<AgySteerReminder>();
    let result = convert_output(&output.item);
    let (body, response, agy_steer_reminder) = match result.and_then(|body| {
        let response = bounded_tool_response(&body)?;
        Ok((body, response))
    }) {
        Ok((body, response)) => (body, response, agy_steer_reminder),
        Err(error) => {
            let payload = match Arc::make_mut(&mut output.item) {
                ResponseItem::FunctionCallOutput { output, .. }
                | ResponseItem::CustomToolCallOutput { output, .. } => output,
                _ => return Err(error),
            };
            let execution = match payload.success {
                Some(true) => "SEN tool succeeded",
                Some(false) => "SEN tool failed",
                None => "SEN tool returned",
            };
            let text = format!(
                "{execution}, but its output was not delivered: {error}. Do not rerun the tool just to recover the output."
            );
            payload.body = FunctionCallOutputBody::Text(text.clone());
            let body = json!({
                "isError": payload.success == Some(false),
                "content": [{"type":"text","text":text}]
            });
            let response = bounded_tool_response(&body)?;
            (body, response, None)
        }
    };
    session
        .record_annotated_conversation_items(&step.turn, &step.settings.model_info, vec![output])
        .await;
    deliver_response(
        &turn,
        &session,
        native_runtime,
        disconnected,
        body,
        response,
        agy_steer_reminder
            .as_ref()
            .map(|reminder| reminder.0.as_str()),
    )
    .await
}

// Discovery and rejected calls are also native tool boundaries for mail and steering.
#[tracing::instrument(skip_all)]
async fn deliver_response(
    turn: &BridgeTurn,
    session: &Arc<Session>,
    native_runtime: NativeRuntime,
    disconnected: CancellationToken,
    mut body: Value,
    (mut response, mut remaining): (Response, u64),
    agy_steer_reminder: Option<&str>,
) -> anyhow::Result<Response> {
    let step = &turn.step;
    if step.turn.reset_pending() {
        return Ok(response);
    }
    if remaining >= 16 * 1024
        && !disconnected.is_cancelled()
        && let Some(reminder) = session.native_reminder(step).await
    {
        let content = body["content"]
            .as_array_mut()
            .context("Missing native tool output")?;
        let text = json!({"type":"text","text":reminder.message()});
        session
            .record_conversation_items(
                &step.turn,
                &step.settings.model_info,
                &[ContextualUserFragment::into(reminder)],
            )
            .await;
        content.push(text);
        (response, remaining) = bounded_tool_response(&body)?;
    }
    if let Some(mailbox) = step.turn.extension_data.get::<super::NativeMailbox>()
        && !turn.stop.is_cancelled()
        && !turn.cancel.is_cancelled()
        && !disconnected.is_cancelled()
    {
        let woke = mailbox.take_wake();
        if woke || native_runtime == NativeRuntime::Agy {
            let count = body["content"].as_array().map(Vec::len);
            let delivery = Delivery::Callback {
                body: &mut body,
                remaining,
                disconnected: &disconnected,
                woke,
                agy_steer_reminder,
            };
            match mailbox.append(session, &step.turn, delivery).await {
                Ok(())
                    if body["content"].as_array().map(Vec::len) != count
                        || body["mailBatch"] == true =>
                {
                    match bounded_tool_response(&body) {
                        Ok((updated, _)) => response = updated,
                        Err(error) => {
                            tracing::warn!(%error, "Native mailbox response exceeded budget")
                        }
                    }
                }
                Ok(()) => {}
                Err(error) if !disconnected.is_cancelled() => {
                    tracing::warn!(%error, "Native mailbox callback failed");
                }
                Err(_) => {}
            }
        }
    }
    Ok(response)
}

fn convert_output(item: &ResponseItem) -> anyhow::Result<Value> {
    let output = match item {
        ResponseItem::FunctionCallOutput { output, .. }
        | ResponseItem::CustomToolCallOutput { output, .. } => output,
        _ => bail!("Unsupported native tool result"),
    };
    let encoded_bytes = match &output.body {
        FunctionCallOutputBody::Text(text) => text.len(),
        FunctionCallOutputBody::ContentItems(items) => items
            .iter()
            .map(|item| match item {
                FunctionCallOutputContentItem::InputText { text } => text.len(),
                FunctionCallOutputContentItem::InputImage {
                    image: ImageReference::Inline { image_url },
                    ..
                } => image_url.len(),
                _ => 0,
            })
            .sum(),
    };
    anyhow::ensure!(
        encoded_bytes <= MAX_IMAGE_RESULT_BYTES,
        "Native tool result exceeds the transport budget"
    );
    let content = match &output.body {
        FunctionCallOutputBody::Text(text) => vec![json!({"type":"text","text":text})],
        FunctionCallOutputBody::ContentItems(items) => items
            .iter()
            .map(|item| match item {
                FunctionCallOutputContentItem::InputText { text } => {
                    Ok(json!({"type":"text","text":text}))
                }
                FunctionCallOutputContentItem::InputImage {
                    image: ImageReference::Inline { image_url },
                    ..
                } => {
                    let normalized = codex_utils_image::load_data_url_for_prompt(
                        image_url,
                        codex_utils_image::PromptImageMode::Original,
                        codex_utils_image::PromptImageDecoder::Legacy,
                    )?
                    .into_data_url();
                    let (metadata, data) = normalized
                        .split_once(',')
                        .context("Native result requires inline image data")?;
                    let mime_type = metadata
                        .strip_prefix("data:")
                        .and_then(|value| value.strip_suffix(";base64"))
                        .context("Native result requires base64 image data")?;
                    Ok(json!({"type":"image", "mimeType":mime_type, "data":data}))
                }
                _ => bail!("Native tool returned unsupported media"),
            })
            .collect::<anyhow::Result<Vec<_>>>()?,
    };
    Ok(json!({"isError":output.success == Some(false), "content":content}))
}
