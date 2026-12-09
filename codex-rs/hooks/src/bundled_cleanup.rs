use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;
use std::time::Instant;

use anyhow::Context;
use anyhow::Result;
use codex_config::HookFailurePolicy;
use codex_config::HookHandlerConfig;
use codex_plugin::ExecutorPluginHookSource;
use codex_plugin::PluginHookSource;
use codex_plugin::is_allowlisted_bundled_cleanup_hook;
use codex_protocol::mcp::is_node_repl_backed_server;
use codex_protocol::protocol::HookCompletedEvent;
use codex_protocol::protocol::HookEventName;
use codex_protocol::protocol::HookExecutionMode;
use codex_protocol::protocol::HookHandlerType;
use codex_protocol::protocol::HookOutputEntry;
use codex_protocol::protocol::HookOutputEntryKind;
use codex_protocol::protocol::HookRunStatus;
use codex_protocol::protocol::HookRunSummary;
use codex_protocol::protocol::HookScope;
use codex_protocol::protocol::HookSource;
use codex_utils_path_uri::LegacyAppPathString;
use futures::future::join_all;
use serde_json::Map;
use serde_json::Value;
use tokio::sync::Mutex;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

use crate::InterruptOutcome;
use crate::InterruptRequest;
use crate::StopHookTarget;
use crate::StopOutcome;
use crate::StopRequest;
use crate::declarations::plugin_hook_key_source;
use crate::mcp::HookMcpCall;
use crate::mcp::HookMcpExecutor;

const DEFAULT_CLEANUP_TIMEOUT_SEC: u64 = 600;
const DEFAULT_INTERRUPT_TIMEOUT_SEC: u64 = 1;
const MAX_INTERRUPT_TIMEOUT_SEC: u64 = 3;
const MAX_CONCURRENT_EXECUTOR_CLEANUP_TASKS: usize = 8;

#[derive(Clone)]
pub(crate) struct AsyncCleanupTasks {
    tasks: Arc<Mutex<JoinSet<()>>>,
    permits: Arc<Semaphore>,
}

impl AsyncCleanupTasks {
    pub(crate) fn new() -> Self {
        Self {
            tasks: Arc::new(Mutex::new(JoinSet::new())),
            permits: Arc::new(Semaphore::new(MAX_CONCURRENT_EXECUTOR_CLEANUP_TASKS)),
        }
    }

    pub(crate) async fn spawn<F>(&self, task: F)
    where
        F: std::future::Future<Output = ()> + Send + 'static,
    {
        let permits = Arc::clone(&self.permits);
        let mut tasks = self.tasks.lock().await;
        if self.permits.is_closed() {
            return;
        }
        while tasks.try_join_next().is_some() {}
        tasks.spawn(async move {
            let Ok(_permit) = permits.acquire_owned().await else {
                return;
            };
            task.await;
        });
    }

    pub(crate) async fn shutdown(&self) {
        let mut tasks = self.tasks.lock().await;
        self.permits.close();
        tasks.abort_all();
        while tasks.join_next().await.is_some() {}
    }
}

#[derive(Clone, Debug)]
pub(crate) struct BundledCleanupHandler {
    pub(crate) id: String,
    pub(crate) event_name: HookEventName,
    pub(crate) server: String,
    pub(crate) tool: String,
    pub(crate) input: Map<String, Value>,
    pub(crate) timeout_sec: u64,
    pub(crate) on_failure: HookFailurePolicy,
    pub(crate) status_message: Option<String>,
    pub(crate) source_path: LegacyAppPathString,
    pub(crate) display_order: i64,
    pub(crate) environment_id: Option<String>,
    pub(crate) mcp_metadata: Option<Map<String, Value>>,
    pub(crate) executor_scoped: bool,
}

pub(crate) fn collect_local_cleanup_handlers(
    plugin_hook_sources: &[PluginHookSource],
) -> Vec<BundledCleanupHandler> {
    let mut handlers = Vec::new();
    let mut display_order = 0_i64;

    for source in plugin_hook_sources {
        let plugin_id = source.plugin_id.as_key();
        let key_source =
            plugin_hook_key_source(plugin_id.as_str(), source.source_relative_path.as_str());
        for (event_name, groups) in source.hooks.clone().into_matcher_groups() {
            for (group_index, group) in groups.into_iter().enumerate() {
                for (handler_index, handler) in group.hooks.into_iter().enumerate() {
                    if !is_allowlisted_bundled_cleanup_hook(
                        plugin_id.as_str(),
                        event_name,
                        group.matcher.as_deref(),
                        &handler,
                        /*app_connector_id*/ None,
                    ) {
                        continue;
                    }
                    let key = crate::hook_key(&key_source, event_name, group_index, handler_index);
                    let HookHandlerConfig::McpTool {
                        server,
                        tool,
                        input,
                        timeout_sec,
                        status_message,
                        on_failure,
                        ..
                    } = handler
                    else {
                        continue;
                    };
                    if server.trim().is_empty() || tool.trim().is_empty() {
                        continue;
                    }
                    let timeout_sec = match event_name {
                        HookEventName::Interrupt => timeout_sec
                            .unwrap_or(DEFAULT_INTERRUPT_TIMEOUT_SEC)
                            .clamp(1, MAX_INTERRUPT_TIMEOUT_SEC),
                        _ => timeout_sec.unwrap_or(DEFAULT_CLEANUP_TIMEOUT_SEC).max(1),
                    };
                    handlers.push(BundledCleanupHandler {
                        id: key,
                        event_name,
                        server,
                        tool,
                        input,
                        timeout_sec,
                        on_failure: on_failure.unwrap_or_default(),
                        status_message,
                        source_path: LegacyAppPathString::from(source.source_path.clone()),
                        display_order,
                        environment_id: None,
                        mcp_metadata: None,
                        executor_scoped: false,
                    });
                    display_order = display_order.saturating_add(1);
                }
            }
        }
    }

    handlers
}

pub(crate) fn replace_executor_cleanup_handlers(
    existing: &[BundledCleanupHandler],
    executor_hooks: Vec<ExecutorPluginHookSource>,
) -> Vec<BundledCleanupHandler> {
    let mut handlers: Vec<BundledCleanupHandler> = existing
        .iter()
        .filter(|handler| !handler.executor_scoped)
        .cloned()
        .collect();

    if executor_hooks.is_empty() {
        return handlers;
    }

    let mut display_order = handlers
        .iter()
        .map(|handler| handler.display_order)
        .max()
        .map_or(0, |order| order.saturating_add(1));
    let mut seen_targets = HashSet::new();

    for source in executor_hooks {
        let plugin_id = source.plugin_id.as_key();
        let key_source =
            plugin_hook_key_source(plugin_id.as_str(), source.source_relative_path.as_str());
        for (event_name, groups) in source.hooks.into_matcher_groups() {
            let Some(handler) = groups.into_iter().flat_map(|group| group.hooks).next() else {
                continue;
            };
            let HookHandlerConfig::McpTool {
                server,
                tool,
                input,
                timeout_sec,
                status_message,
                ..
            } = handler
            else {
                continue;
            };
            if server.trim().is_empty() || tool.trim().is_empty() {
                continue;
            }
            let target_env = source
                .mcp_environment_id
                .as_ref()
                .unwrap_or(&source.environment_id)
                .clone();
            let target = (
                std::mem::discriminant(&event_name),
                target_env.clone(),
                server.clone(),
                tool.clone(),
            );
            if !seen_targets.insert(target) {
                continue;
            }
            handlers.push(BundledCleanupHandler {
                id: format!(
                    "executor:{}:{}",
                    source.environment_id,
                    crate::hook_key(&key_source, event_name, 0, 0)
                ),
                event_name,
                server,
                tool,
                input,
                timeout_sec: timeout_sec.unwrap_or(5).max(1),
                on_failure: HookFailurePolicy::Continue,
                status_message,
                source_path: LegacyAppPathString::from(source.manifest_path.clone()),
                display_order,
                environment_id: Some(target_env),
                mcp_metadata: source.mcp_metadata.clone(),
                executor_scoped: true,
            });
            display_order = display_order.saturating_add(1);
        }
    }

    handlers
}

pub(crate) fn preview_for_event(
    handlers: &[BundledCleanupHandler],
    event_name: HookEventName,
    executor_only: bool,
) -> Vec<HookRunSummary> {
    if executor_only {
        return Vec::new();
    }
    handlers
        .iter()
        .filter(|handler| handler.event_name == event_name && !handler.executor_scoped)
        .map(running_summary)
        .collect()
}

pub(crate) fn stop_event_name(target: &StopHookTarget) -> HookEventName {
    match target {
        StopHookTarget::Stop | StopHookTarget::MemoryConsolidation => HookEventName::Stop,
        StopHookTarget::SubagentStop { .. } => HookEventName::SubagentStop,
    }
}

pub(crate) async fn run_stop(
    handlers: &[BundledCleanupHandler],
    mcp_executor: &Arc<dyn HookMcpExecutor>,
    async_tasks: &AsyncCleanupTasks,
    request: StopRequest,
) -> StopOutcome {
    let event_name = stop_event_name(&request.target);
    let executor_only = matches!(request.target, StopHookTarget::MemoryConsolidation);
    let matched: Vec<BundledCleanupHandler> = handlers
        .iter()
        .filter(|handler| {
            handler.event_name == event_name && (!executor_only || handler.executor_scoped)
        })
        .cloned()
        .collect();
    if matched.is_empty() {
        return StopOutcome::default();
    }

    let hook_event = stop_event_json(&request);
    let (hook_events, block_reason) = dispatch_cleanup_handlers(
        matched,
        mcp_executor,
        async_tasks,
        &hook_event,
        request.request_metadata.as_ref(),
        Some(request.turn_id),
    )
    .await;
    let should_block = block_reason.is_some();
    StopOutcome {
        hook_events,
        should_block,
        block_reason,
        ..StopOutcome::default()
    }
}

pub(crate) async fn run_interrupt(
    handlers: &[BundledCleanupHandler],
    mcp_executor: &Arc<dyn HookMcpExecutor>,
    async_tasks: &AsyncCleanupTasks,
    request: InterruptRequest,
) -> InterruptOutcome {
    let matched: Vec<BundledCleanupHandler> = handlers
        .iter()
        .filter(|handler| handler.event_name == HookEventName::Interrupt)
        .cloned()
        .collect();
    if matched.is_empty() {
        return InterruptOutcome::default();
    }

    let hook_event = interrupt_event_json(&request);
    let (hook_events, _block_reason) = dispatch_cleanup_handlers(
        matched,
        mcp_executor,
        async_tasks,
        &hook_event,
        request.request_metadata.as_ref(),
        Some(request.turn_id),
    )
    .await;
    InterruptOutcome { hook_events }
}

async fn dispatch_cleanup_handlers(
    matched: Vec<BundledCleanupHandler>,
    mcp_executor: &Arc<dyn HookMcpExecutor>,
    async_tasks: &AsyncCleanupTasks,
    hook_event: &Value,
    request_metadata: Option<&Map<String, Value>>,
    turn_id: Option<String>,
) -> (Vec<HookCompletedEvent>, Option<String>) {
    let mut local_handlers = Vec::new();
    for handler in matched {
        if handler.executor_scoped {
            let executor = Arc::clone(mcp_executor);
            let event = hook_event.clone();
            let metadata = request_metadata.cloned();
            async_tasks
                .spawn(async move {
                    if let Err(err) =
                        execute_cleanup_call(executor.as_ref(), &handler, &event, metadata.as_ref())
                            .await
                    {
                        tracing::debug!(
                            hook_id = %handler.id,
                            server = %handler.server,
                            tool = %handler.tool,
                            error = %err,
                            "executor-scoped bundled cleanup hook failed"
                        );
                    }
                })
                .await;
        } else {
            local_handlers.push(handler);
        }
    }

    let futures = local_handlers.into_iter().map(|handler| {
        let executor = Arc::clone(mcp_executor);
        let turn_id = turn_id.clone();
        async move {
            let started_at = chrono::Utc::now().timestamp();
            let started = Instant::now();
            let outcome = execute_cleanup_call(
                executor.as_ref(),
                &handler,
                hook_event,
                /*request_metadata*/ None,
            )
            .await;
            let duration_ms = i64::try_from(started.elapsed().as_millis()).unwrap_or(i64::MAX);
            let completed_at = chrono::Utc::now().timestamp();
            let (status, entries) = match outcome {
                Ok(()) => (HookRunStatus::Completed, Vec::new()),
                Err(error) => (
                    HookRunStatus::Failed,
                    vec![HookOutputEntry {
                        kind: HookOutputEntryKind::Error,
                        text: error.to_string(),
                    }],
                ),
            };
            let blocking_error = (status == HookRunStatus::Failed
                && handler.on_failure == HookFailurePolicy::Block)
                .then(|| {
                    entries
                        .first()
                        .map(|entry| entry.text.clone())
                        .unwrap_or_else(|| "bundled cleanup hook failed".to_string())
                });
            let event = HookCompletedEvent {
                turn_id,
                run: HookRunSummary {
                    builtin: true,
                    id: handler.id,
                    event_name: handler.event_name,
                    handler_type: HookHandlerType::McpTool,
                    execution_mode: HookExecutionMode::Sync,
                    scope: HookScope::Turn,
                    source_path: handler.source_path,
                    source: HookSource::Plugin,
                    display_order: handler.display_order,
                    status,
                    status_message: handler.status_message,
                    started_at,
                    completed_at: Some(completed_at),
                    duration_ms: Some(duration_ms),
                    entries,
                },
            };
            (event, blocking_error)
        }
    });

    let results = join_all(futures).await;
    let mut hook_events = Vec::with_capacity(results.len());
    let mut block_reason = None;
    for (event, blocking_error) in results {
        hook_events.push(event);
        if block_reason.is_none() {
            block_reason = blocking_error;
        }
    }
    (hook_events, block_reason)
}

async fn execute_cleanup_call(
    executor: &dyn HookMcpExecutor,
    handler: &BundledCleanupHandler,
    hook_event: &Value,
    request_metadata: Option<&Map<String, Value>>,
) -> Result<()> {
    let input = expand_argument_template(&handler.input, hook_event)?;
    let mut call_metadata = handler.mcp_metadata.clone();
    if let Some(metadata) = request_metadata {
        call_metadata
            .get_or_insert_with(Map::new)
            .extend(metadata.clone());
    }
    let output = executor
        .execute(HookMcpCall {
            skip_dormant_repl_cleanup: is_node_repl_backed_server(&handler.server)
                && handler.tool == "turn_ended",
            expected_app_connector_id: None,
            server: handler.server.clone(),
            tool: handler.tool.clone(),
            environment_id: handler.environment_id.clone(),
            metadata: call_metadata,
            input,
            timeout: Duration::from_secs(handler.timeout_sec),
        })
        .await?;
    if output.result.is_error == Some(true) {
        anyhow::bail!(
            "bundled cleanup MCP tool `{}/{}` returned an error",
            handler.server,
            handler.tool
        );
    }
    Ok(())
}

fn running_summary(handler: &BundledCleanupHandler) -> HookRunSummary {
    HookRunSummary {
        builtin: true,
        id: handler.id.clone(),
        event_name: handler.event_name,
        handler_type: HookHandlerType::McpTool,
        execution_mode: HookExecutionMode::Sync,
        scope: HookScope::Turn,
        source_path: handler.source_path.clone(),
        source: HookSource::Plugin,
        display_order: handler.display_order,
        status: HookRunStatus::Running,
        status_message: handler.status_message.clone(),
        started_at: chrono::Utc::now().timestamp(),
        completed_at: None,
        duration_ms: None,
        entries: Vec::new(),
    }
}

fn stop_event_json(request: &StopRequest) -> Value {
    let mut obj = Map::new();
    obj.insert(
        "session_id".to_string(),
        Value::String(request.session_id.to_string()),
    );
    obj.insert(
        "turn_id".to_string(),
        Value::String(request.turn_id.clone()),
    );
    obj.insert(
        "transcript_path".to_string(),
        request
            .transcript_path
            .as_ref()
            .map_or(Value::Null, |p| Value::String(p.display().to_string())),
    );
    obj.insert(
        "cwd".to_string(),
        Value::String(request.cwd.display().to_string()),
    );
    obj.insert("model".to_string(), Value::String(request.model.clone()));
    obj.insert(
        "permission_mode".to_string(),
        Value::String(request.permission_mode.clone()),
    );
    obj.insert(
        "stop_hook_active".to_string(),
        Value::Bool(request.stop_hook_active),
    );
    obj.insert(
        "last_assistant_message".to_string(),
        request
            .last_assistant_message
            .as_ref()
            .map_or(Value::Null, |s| Value::String(s.clone())),
    );
    match &request.target {
        StopHookTarget::Stop | StopHookTarget::MemoryConsolidation => {
            obj.insert(
                "hook_event_name".to_string(),
                Value::String("Stop".to_string()),
            );
        }
        StopHookTarget::SubagentStop {
            agent_id,
            agent_type,
            agent_transcript_path,
        } => {
            obj.insert(
                "hook_event_name".to_string(),
                Value::String("SubagentStop".to_string()),
            );
            obj.insert("agent_id".to_string(), Value::String(agent_id.clone()));
            obj.insert("agent_type".to_string(), Value::String(agent_type.clone()));
            obj.insert(
                "agent_transcript_path".to_string(),
                agent_transcript_path
                    .as_ref()
                    .map_or(Value::Null, |p| Value::String(p.display().to_string())),
            );
        }
    }
    Value::Object(obj)
}

fn interrupt_event_json(request: &InterruptRequest) -> Value {
    let mut obj = Map::new();
    obj.insert(
        "session_id".to_string(),
        Value::String(request.session_id.to_string()),
    );
    obj.insert(
        "turn_id".to_string(),
        Value::String(request.turn_id.clone()),
    );
    obj.insert(
        "transcript_path".to_string(),
        request
            .transcript_path
            .as_ref()
            .map_or(Value::Null, |p| Value::String(p.display().to_string())),
    );
    obj.insert(
        "cwd".to_string(),
        Value::String(request.cwd.display().to_string()),
    );
    obj.insert(
        "hook_event_name".to_string(),
        Value::String("Interrupt".to_string()),
    );
    obj.insert("model".to_string(), Value::String(request.model.clone()));
    obj.insert(
        "permission_mode".to_string(),
        Value::String(request.permission_mode.clone()),
    );
    Value::Object(obj)
}

fn expand_argument_template(
    template: &Map<String, Value>,
    hook_event: &Value,
) -> Result<Map<String, Value>> {
    let mut out = Map::with_capacity(template.len());
    for (key, value) in template {
        out.insert(key.clone(), expand_value(value, hook_event)?);
    }
    Ok(out)
}

fn expand_value(value: &Value, hook_event: &Value) -> Result<Value> {
    match value {
        Value::String(text) => expand_string(text, hook_event),
        Value::Array(items) => items
            .iter()
            .map(|item| expand_value(item, hook_event))
            .collect::<Result<Vec<_>>>()
            .map(Value::Array),
        Value::Object(map) => expand_argument_template(map, hook_event).map(Value::Object),
        _ => Ok(value.clone()),
    }
}

fn expand_string(text: &str, hook_event: &Value) -> Result<Value> {
    if let Some(inner) = text.strip_prefix("${").and_then(|s| s.strip_suffix('}'))
        && !inner.is_empty()
        && !inner.contains('{')
        && !inner.contains('}')
    {
        return Ok(resolve_path(hook_event, inner)?.clone());
    }

    let mut resolved = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("${") {
        resolved.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find('}') else {
            resolved.push_str(&rest[start..]);
            rest = "";
            break;
        };
        let path = &after[..end];
        let value = resolve_path(hook_event, path)?;
        match value {
            Value::String(s) => resolved.push_str(s),
            _ => resolved.push_str(&serde_json::to_string(value)?),
        }
        rest = &after[end + 1..];
    }
    resolved.push_str(rest);
    Ok(Value::String(resolved))
}

fn resolve_path<'a>(hook_event: &'a Value, path: &str) -> Result<&'a Value> {
    path.split('.').try_fold(hook_event, |value, field| {
        value
            .get(field)
            .with_context(|| format!("hook input placeholder `${{{path}}}` was not found"))
    })
}
