mod executor;

pub(crate) use executor::prepare_executor_hook_sources;

use std::sync::Arc;
use std::time::Duration;

use codex_analytics::HookRunFact;
use codex_analytics::build_track_events_context;
use codex_hooks::InterruptRequest;
use codex_hooks::StopHookTarget;
use codex_hooks::StopOutcome;
use codex_hooks::SubagentHookContext;
use codex_hooks::hook_execution_mode_label;
use codex_hooks::hook_handler_type_label;
use codex_otel::HOOK_RUN_DURATION_METRIC;
use codex_otel::HOOK_RUN_METRIC;
use codex_protocol::models::ContentItem;
use codex_protocol::models::ResponseItem;
use codex_protocol::protocol::AskForApproval;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::HookCompletedEvent;
use codex_protocol::protocol::HookEventName;
use codex_protocol::protocol::HookExecutionMode;
use codex_protocol::protocol::HookHandlerType;
use codex_protocol::protocol::HookRunStatus;
use codex_protocol::protocol::HookRunSummary;
use codex_protocol::protocol::HookSource;
use codex_protocol::protocol::HookStartedEvent;
use codex_protocol::protocol::InternalSessionSource;
use codex_protocol::protocol::SessionSource;
use codex_protocol::protocol::SubAgentSource;
use codex_rollout::state_db;
use codex_thread_store::ReadThreadParams;
use serde_json::Map;
use serde_json::Value;
use tokio::sync::Mutex;
use tracing::instrument;

use crate::event_mapping::is_contextual_user_message_content;
use crate::event_mapping::user_input_parts;
use crate::session::session::Session;
use crate::session::step_context::StepContext;
use crate::session::turn_context::TurnContext;
use crate::state::TurnState;
use crate::turn_metadata::ExecutionMetadata;

fn build_request_metadata(
    step_context: Option<&StepContext>,
    turn_context: &TurnContext,
) -> Map<String, Value> {
    let settings = step_context
        .map(|step_context| step_context.settings.as_ref())
        .unwrap_or(turn_context.initial_settings.as_ref());
    turn_context
        .turn_metadata_state
        .current_meta_value_for_mcp_request(ExecutionMetadata::from_settings(settings))
        .map(|turn_metadata| {
            Map::from_iter([(
                crate::X_CODEX_TURN_METADATA_HEADER.to_string(),
                turn_metadata,
            )])
        })
        .unwrap_or_default()
}

#[instrument(level = "trace", skip_all)]
pub(crate) async fn run_turn_stop_hooks(
    sess: &Arc<Session>,
    step_context: &Arc<StepContext>,
    stop_hook_active: bool,
    last_assistant_message: Option<&str>,
) -> StopOutcome {
    let turn_context = &step_context.turn;
    let subagent = lifecycle_subagent_hook_context(sess, turn_context);
    let mut target = match (&turn_context.session_source, subagent) {
        (_, Some(context)) => StopHookTarget::SubagentStop {
            agent_id: context.agent_id,
            agent_type: context.agent_type,
            agent_transcript_path: None,
        },
        (SessionSource::SubAgent(_), None) => return StopOutcome::default(),
        (SessionSource::Internal(InternalSessionSource::MemoryConsolidation), None) => {
            StopHookTarget::MemoryConsolidation
        }
        (_, None) => StopHookTarget::Stop,
    };
    let hooks = sess
        .hooks()
        .with_executor_hooks(step_context.executor_hook_sources.clone());
    if !hooks.has_stop(&target) {
        return StopOutcome::default();
    }
    let transcript_path = match &mut target {
        StopHookTarget::Stop | StopHookTarget::MemoryConsolidation => {
            sess.hook_transcript_path().await
        }
        StopHookTarget::SubagentStop {
            agent_transcript_path,
            ..
        } => {
            *agent_transcript_path = sess.hook_transcript_path().await;
            // A hosted session ID identifies the root, which may not be the immediate parent.
            if let Some(parent_thread_id) = turn_context
                .session_source
                .parent_thread_id()
                .or(turn_context.parent_thread_id)
            {
                match sess
                    .services
                    .thread_store
                    .read_thread(ReadThreadParams {
                        thread_id: parent_thread_id,
                        include_archived: true,
                        include_history: false,
                    })
                    .await
                {
                    Ok(thread) => thread.rollout_path,
                    Err(error) => {
                        tracing::warn!(
                            parent_thread_id = %parent_thread_id,
                            error = %error,
                            "failed to resolve parent transcript path for subagent hook"
                        );
                        None
                    }
                }
            } else {
                None
            }
        }
    };
    let request_metadata = build_request_metadata(Some(step_context), turn_context);
    let request = codex_hooks::StopRequest {
        session_id: sess.session_id().into(),
        turn_id: turn_context.sub_id.clone(),
        #[allow(deprecated)]
        cwd: turn_context.cwd.clone(),
        transcript_path,
        model: turn_context.model_info().slug.clone(),
        permission_mode: hook_permission_mode(turn_context.approval_policy()),
        request_metadata: (!request_metadata.is_empty()).then_some(request_metadata),
        stop_hook_active,
        last_assistant_message: last_assistant_message.map(str::to_owned),
        target,
    };
    emit_hook_started_events(sess, turn_context, hooks.preview_stop(&request)).await;

    let mut outcome = hooks.run_stop(request).await;
    emit_hook_completed_events(sess, turn_context, std::mem::take(&mut outcome.hook_events)).await;
    outcome
}

pub(crate) async fn run_turn_interrupt_hooks(
    sess: &Arc<Session>,
    turn_context: &Arc<TurnContext>,
    turn_state: &Mutex<TurnState>,
) {
    if matches!(&turn_context.session_source, SessionSource::SubAgent(_)) {
        return;
    }

    // The active turn has already been detached. Reuse only its last executing step's discovery.
    let last_known_step_context = turn_state.lock().await.last_known_step_context.clone();
    let executor_hook_sources = last_known_step_context
        .as_deref()
        .map(|step| step.executor_hook_sources.clone())
        .unwrap_or_default();

    let hooks = sess.hooks().with_executor_hooks(executor_hook_sources);
    if !hooks.has_interrupt() {
        return;
    }
    let preview_runs = hooks.preview_interrupt();
    let request_metadata = build_request_metadata(last_known_step_context.as_deref(), turn_context);
    let request = InterruptRequest {
        session_id: sess.session_id().into(),
        turn_id: turn_context.sub_id.clone(),
        #[allow(deprecated)]
        cwd: turn_context.cwd.clone(),
        transcript_path: sess.hook_transcript_path().await,
        model: turn_context.model_info().slug.clone(),
        permission_mode: hook_permission_mode(turn_context.approval_policy()),
        request_metadata: (!request_metadata.is_empty()).then_some(request_metadata),
    };
    if let Err(err) = sess.flush_rollout().await {
        tracing::warn!("failed to flush transcript before Interrupt hook: {err}");
    }
    emit_hook_started_events(sess, turn_context, preview_runs).await;

    let outcome = hooks.run_interrupt(request).await;
    emit_hook_completed_events(sess, turn_context, outcome.hook_events).await;
}

pub(crate) fn legacy_notify_input_messages<'a>(
    input: impl IntoIterator<Item = &'a ResponseItem>,
) -> Vec<String> {
    input
        .into_iter()
        .filter_map(|item| {
            let ResponseItem::Message { role, content, .. } = item else {
                return None;
            };
            if role != "user" || is_contextual_user_message_content(content) {
                return None;
            }
            Some(
                user_input_parts(content)
                    .filter_map(|(_, part)| match part {
                        ContentItem::InputText { text } => Some(text.as_str()),
                        ContentItem::InputImage { .. }
                        | ContentItem::InputAudio { .. }
                        | ContentItem::OutputText { .. } => None,
                    })
                    .collect(),
            )
        })
        .collect()
}

#[instrument(level = "trace", skip_all)]
pub(crate) fn run_legacy_after_agent_hook(
    sess: &Arc<Session>,
    turn_context: &Arc<TurnContext>,
    input_messages: Vec<String>,
    last_assistant_message: Option<&str>,
) {
    let hooks = sess.hooks();
    let Some(notifier) = &hooks.notify else {
        return;
    };
    if let Err(error) = notifier.send(&codex_hooks::HookPayload {
        session_id: sess.session_id().into(),
        #[allow(deprecated)]
        cwd: turn_context.cwd.clone(),
        client: turn_context.app_server_client_name.clone(),
        triggered_at: chrono::Utc::now(),
        hook_event: codex_hooks::HookEvent::AfterAgent {
            event: codex_hooks::HookEventAfterAgent {
                thread_id: sess.thread_id,
                turn_id: turn_context.sub_id.clone(),
                input_messages,
                last_assistant_message: last_assistant_message.map(str::to_owned),
            },
        },
    }) {
        tracing::warn!(turn_id = %turn_context.sub_id, %error, "legacy notify failed; continuing");
    }
}

fn should_emit_hook_notification(run: &HookRunSummary) -> bool {
    !run.builtin && run.execution_mode == HookExecutionMode::Sync
}

async fn emit_hook_started_events(
    sess: &Arc<Session>,
    turn_context: &Arc<TurnContext>,
    preview_runs: Vec<HookRunSummary>,
) {
    for run in preview_runs
        .into_iter()
        .filter(should_emit_hook_notification)
    {
        sess.send_event(
            turn_context,
            EventMsg::HookStarted(HookStartedEvent {
                turn_id: Some(turn_context.sub_id.clone()),
                run,
            }),
        )
        .await;
    }
}

async fn emit_hook_completed_events(
    sess: &Arc<Session>,
    turn_context: &Arc<TurnContext>,
    completed_events: Vec<HookCompletedEvent>,
) {
    if turn_context.config.memories.disable_on_external_context
        && completed_events.iter().any(|completed| {
            completed.run.handler_type == HookHandlerType::McpTool
                && matches!(
                    completed.run.status,
                    HookRunStatus::Completed | HookRunStatus::Blocked | HookRunStatus::Stopped
                )
        })
    {
        state_db::mark_thread_memory_mode_polluted(
            sess.services.state_db.as_deref(),
            sess.thread_id,
            "mcp_tool_hook",
        )
        .await;
    }

    for completed in completed_events {
        emit_hook_completed_metrics(turn_context, &completed);
        track_hook_completed_analytics(sess, turn_context, &completed);
        if should_emit_hook_notification(&completed.run) {
            sess.send_event(turn_context, EventMsg::HookCompleted(completed))
                .await;
        }
    }
}

fn emit_hook_completed_metrics(turn_context: &TurnContext, completed: &HookCompletedEvent) {
    let tags = hook_run_metric_tags(&completed.run);
    turn_context
        .session_telemetry
        .counter(HOOK_RUN_METRIC, /*inc*/ 1, &tags);
    if let Some(duration_ms) = completed.run.duration_ms
        && let Ok(duration_ms) = u64::try_from(duration_ms)
    {
        turn_context.session_telemetry.record_duration(
            HOOK_RUN_DURATION_METRIC,
            Duration::from_millis(duration_ms),
            &tags,
        );
    }
}

fn track_hook_completed_analytics(
    sess: &Arc<Session>,
    turn_context: &Arc<TurnContext>,
    completed: &HookCompletedEvent,
) {
    let (tracking, hook) =
        hook_run_analytics_payload(sess.thread_id.to_string(), turn_context, completed);
    sess.services
        .analytics_events_client
        .track_hook_run(tracking, hook);
}

fn hook_run_analytics_payload(
    thread_id: String,
    turn_context: &TurnContext,
    completed: &HookCompletedEvent,
) -> (codex_analytics::TrackEventsContext, HookRunFact) {
    (
        build_track_events_context(
            turn_context.model_info().slug.clone(),
            thread_id,
            completed
                .turn_id
                .clone()
                .unwrap_or_else(|| turn_context.sub_id.clone()),
            turn_context.originator.clone(),
            /*turn_metadata*/ None,
        ),
        HookRunFact {
            event_name: completed.run.event_name,
            hook_source: completed.run.source,
            handler_type: completed.run.handler_type,
            execution_mode: completed.run.execution_mode,
            status: completed.run.status,
        },
    )
}

fn hook_run_metric_tags(run: &HookRunSummary) -> [(&'static str, &'static str); 5] {
    let hook_name = match run.event_name {
        HookEventName::PreToolUse => "PreToolUse",
        HookEventName::PermissionRequest => "PermissionRequest",
        HookEventName::PostToolUse => "PostToolUse",
        HookEventName::PreCompact => "PreCompact",
        HookEventName::PostCompact => "PostCompact",
        HookEventName::PreModelRequest => "PreModelRequest",
        HookEventName::PostModelRequest => "PostModelRequest",
        HookEventName::SessionStart => "SessionStart",
        HookEventName::SessionEnd => "SessionEnd",
        HookEventName::UserPromptSubmit => "UserPromptSubmit",
        HookEventName::SubagentStart => "SubagentStart",
        HookEventName::SubagentStop => "SubagentStop",
        HookEventName::Stop => "Stop",
        HookEventName::Interrupt => "Interrupt",
    };
    let hook_source = match run.source {
        HookSource::System => "system",
        HookSource::User => "user",
        HookSource::Project => "project",
        HookSource::Mdm => "mdm",
        HookSource::SessionFlags => "session_flags",
        HookSource::Plugin => "plugin",
        HookSource::CloudRequirements => "cloud_requirements",
        HookSource::CloudManagedConfig => "cloud_managed_config",
        HookSource::LegacyManagedConfigFile => "legacy_managed_config_file",
        HookSource::LegacyManagedConfigMdm => "legacy_managed_config_mdm",
        HookSource::Unknown => "unknown",
    };
    let status = match run.status {
        HookRunStatus::Running => "running",
        HookRunStatus::Completed => "completed",
        HookRunStatus::Failed => "failed",
        HookRunStatus::Blocked => "blocked",
        HookRunStatus::Stopped => "stopped",
    };
    [
        ("hook_name", hook_name),
        ("source", hook_source),
        ("status", status),
        ("handler_type", hook_handler_type_label(run.handler_type)),
        (
            "execution_mode",
            hook_execution_mode_label(run.execution_mode),
        ),
    ]
}

fn hook_permission_mode(approval_policy: AskForApproval) -> String {
    match approval_policy {
        AskForApproval::Never => "bypassPermissions",
        AskForApproval::UnlessTrusted | AskForApproval::OnRequest | AskForApproval::Granular(_) => {
            "default"
        }
    }
    .to_string()
}

/// Hosted workers keep the host's session source and inherit the root's session ID.
fn lifecycle_subagent_hook_context(
    sess: &Arc<Session>,
    turn_context: &TurnContext,
) -> Option<SubagentHookContext> {
    if sess.is_hosted_worker() && !turn_context.session_source.is_non_root_agent() {
        return Some(subagent_hook_context(sess, /*agent_role*/ &None));
    }
    thread_spawn_subagent_hook_context(sess, turn_context)
}

fn thread_spawn_subagent_hook_context(
    sess: &Arc<Session>,
    turn_context: &TurnContext,
) -> Option<SubagentHookContext> {
    match &turn_context.session_source {
        SessionSource::SubAgent(SubAgentSource::ThreadSpawn { agent_role, .. }) => {
            Some(subagent_hook_context(sess, agent_role))
        }
        _ => None,
    }
}

fn subagent_hook_context(sess: &Arc<Session>, agent_role: &Option<String>) -> SubagentHookContext {
    SubagentHookContext {
        agent_id: sess.thread_id().to_string(),
        agent_type: agent_role
            .clone()
            .unwrap_or_else(|| crate::agent::role::DEFAULT_ROLE_NAME.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use codex_otel::HOOK_RUN_DURATION_METRIC;
    use codex_otel::HOOK_RUN_METRIC;
    use codex_otel::MetricsClient;
    use codex_otel::MetricsConfig;
    use codex_protocol::protocol::HookEventName;
    use codex_protocol::protocol::HookExecutionMode;
    use codex_protocol::protocol::HookHandlerType;
    use codex_protocol::protocol::HookRunStatus;
    use codex_protocol::protocol::HookScope;
    use codex_protocol::protocol::HookSource;
    use opentelemetry_sdk::metrics::InMemoryMetricExporter;
    use opentelemetry_sdk::metrics::data::AggregatedMetrics;
    use opentelemetry_sdk::metrics::data::HistogramDataPoint;
    use opentelemetry_sdk::metrics::data::MetricData;
    use opentelemetry_sdk::metrics::data::SumDataPoint;
    use pretty_assertions::assert_eq;

    use super::emit_hook_completed_events;
    use super::emit_hook_started_events;
    use super::hook_run_analytics_payload;
    use super::hook_run_metric_tags;
    use crate::session::tests::make_session_and_context;
    use crate::session::tests::make_session_and_context_with_rx;
    use codex_protocol::protocol::HookCompletedEvent;
    use codex_protocol::protocol::HookRunSummary;
    use codex_utils_absolute_path::test_support::PathBufExt;
    use codex_utils_absolute_path::test_support::test_path_buf;

    #[tokio::test]
    async fn hook_lifecycle_notifications_hide_builtin_and_async_runs_but_preserve_metrics() {
        let metrics = MetricsClient::new(
            MetricsConfig::in_memory(
                "test",
                "codex-core",
                env!("CARGO_PKG_VERSION"),
                InMemoryMetricExporter::default(),
            )
            .with_runtime_reader(),
        )
        .expect("in-memory metrics client");
        let (session, mut turn_context, events) = make_session_and_context_with_rx().await;
        let turn_context_mut = Arc::get_mut(&mut turn_context).expect("single turn context ref");
        turn_context_mut.session_telemetry = turn_context_mut
            .session_telemetry
            .clone()
            .with_metrics(metrics.clone());
        let mut synchronous_run = sample_hook_run(HookRunStatus::Running, HookSource::User);
        synchronous_run.id = "synchronous-hook".to_string();
        let mut asynchronous_run = synchronous_run.clone();
        asynchronous_run.id = "asynchronous-hook".to_string();
        asynchronous_run.execution_mode = HookExecutionMode::Async;
        let mut builtin_run = synchronous_run.clone();
        builtin_run.id = "builtin-hook".to_string();
        builtin_run.builtin = true;
        builtin_run.source = HookSource::Plugin;
        builtin_run.handler_type = HookHandlerType::McpTool;

        emit_hook_started_events(
            &session,
            &turn_context,
            vec![
                builtin_run.clone(),
                asynchronous_run.clone(),
                synchronous_run.clone(),
            ],
        )
        .await;

        let started = events.try_recv().expect("synchronous hook should start");
        assert!(matches!(
            started.msg,
            codex_protocol::protocol::EventMsg::HookStarted(event)
                if event.run.id == synchronous_run.id
        ));
        assert!(events.try_recv().is_err());

        builtin_run.status = HookRunStatus::Completed;
        asynchronous_run.status = HookRunStatus::Completed;
        synchronous_run.status = HookRunStatus::Completed;
        emit_hook_completed_events(
            &session,
            &turn_context,
            vec![
                HookCompletedEvent {
                    turn_id: Some(turn_context.sub_id.clone()),
                    run: builtin_run,
                },
                HookCompletedEvent {
                    turn_id: Some(turn_context.sub_id.clone()),
                    run: asynchronous_run,
                },
                HookCompletedEvent {
                    turn_id: Some(turn_context.sub_id.clone()),
                    run: synchronous_run.clone(),
                },
            ],
        )
        .await;

        let completed = events.try_recv().expect("synchronous hook should complete");
        assert!(matches!(
            completed.msg,
            codex_protocol::protocol::EventMsg::HookCompleted(event)
                if event.run.id == synchronous_run.id
        ));
        assert!(events.try_recv().is_err());

        let snapshot = metrics.snapshot().expect("metrics snapshot");
        let counter = snapshot
            .scope_metrics()
            .flat_map(opentelemetry_sdk::metrics::data::ScopeMetrics::metrics)
            .find(|metric| metric.name() == HOOK_RUN_METRIC)
            .expect("hook run counter");
        let AggregatedMetrics::U64(MetricData::Sum(sum)) = counter.data() else {
            panic!("expected hook run counter");
        };
        assert_eq!(sum.data_points().map(SumDataPoint::value).sum::<u64>(), 3);

        let duration = snapshot
            .scope_metrics()
            .flat_map(opentelemetry_sdk::metrics::data::ScopeMetrics::metrics)
            .find(|metric| metric.name() == HOOK_RUN_DURATION_METRIC)
            .expect("hook run duration histogram");
        let AggregatedMetrics::F64(MetricData::Histogram(histogram)) = duration.data() else {
            panic!("expected hook run duration histogram");
        };
        assert_eq!(
            histogram
                .data_points()
                .map(HistogramDataPoint::sum)
                .sum::<f64>(),
            81.0,
        );
    }

    #[tokio::test]
    async fn hook_run_analytics_payload_uses_completed_turn_id() {
        let (_session, turn_context) = make_session_and_context().await;
        let completed = HookCompletedEvent {
            turn_id: Some("turn-from-hook".to_string()),
            run: sample_hook_run(HookRunStatus::Blocked, HookSource::Project),
        };

        let (tracking, hook) =
            hook_run_analytics_payload("thread-123".to_string(), &turn_context, &completed);

        assert_eq!(tracking.thread_id, "thread-123");
        assert_eq!(tracking.turn_id, "turn-from-hook");
        assert_eq!(tracking.model_slug, turn_context.model_info().slug);
        assert_eq!(hook.event_name, HookEventName::Stop);
        assert_eq!(hook.handler_type, HookHandlerType::Command);
        assert_eq!(hook.execution_mode, HookExecutionMode::Sync);
        assert_eq!(hook.hook_source, HookSource::Project);
        assert_eq!(hook.status, HookRunStatus::Blocked);
    }

    #[tokio::test]
    async fn hook_run_analytics_payload_falls_back_to_turn_context_id() {
        let (_session, turn_context) = make_session_and_context().await;
        let mut run = sample_hook_run(HookRunStatus::Failed, HookSource::Unknown);
        run.handler_type = HookHandlerType::Prompt;
        run.execution_mode = HookExecutionMode::Async;
        let completed = HookCompletedEvent { turn_id: None, run };

        let (tracking, hook) =
            hook_run_analytics_payload("thread-123".to_string(), &turn_context, &completed);

        assert_eq!(tracking.turn_id, turn_context.sub_id);
        assert_eq!(hook.handler_type, HookHandlerType::Prompt);
        assert_eq!(hook.execution_mode, HookExecutionMode::Async);
        assert_eq!(hook.hook_source, HookSource::Unknown);
        assert_eq!(hook.status, HookRunStatus::Failed);
    }

    #[test]
    fn hook_run_metric_tags_match_analytics_shape() {
        let mut run = sample_hook_run(HookRunStatus::Blocked, HookSource::Project);
        run.handler_type = HookHandlerType::McpTool;

        assert_eq!(
            hook_run_metric_tags(&run),
            [
                ("hook_name", "Stop"),
                ("source", "project"),
                ("status", "blocked"),
                ("handler_type", "mcp_tool"),
                ("execution_mode", "sync"),
            ]
        );

        let cloud_requirements =
            sample_hook_run(HookRunStatus::Blocked, HookSource::CloudRequirements);

        assert_eq!(
            hook_run_metric_tags(&cloud_requirements),
            [
                ("hook_name", "Stop"),
                ("source", "cloud_requirements"),
                ("status", "blocked"),
                ("handler_type", "command"),
                ("execution_mode", "sync"),
            ]
        );
    }

    #[test]
    fn hook_run_metric_tags_include_expanded_hook_sources() {
        let mut run = sample_hook_run(HookRunStatus::Completed, HookSource::LegacyManagedConfigMdm);
        run.execution_mode = HookExecutionMode::Async;

        assert_eq!(
            hook_run_metric_tags(&run),
            [
                ("hook_name", "Stop"),
                ("source", "legacy_managed_config_mdm"),
                ("status", "completed"),
                ("handler_type", "command"),
                ("execution_mode", "async"),
            ]
        );
    }

    fn sample_hook_run(status: HookRunStatus, source: HookSource) -> HookRunSummary {
        HookRunSummary {
            id: "stop:0:/tmp/hooks.json".to_string(),
            event_name: HookEventName::Stop,
            handler_type: HookHandlerType::Command,
            execution_mode: HookExecutionMode::Sync,
            builtin: false,
            scope: HookScope::Turn,
            source_path: test_path_buf("/tmp/hooks.json").abs().into(),
            source,
            display_order: 0,
            status,
            status_message: None,
            started_at: 10,
            completed_at: Some(37),
            duration_ms: Some(27),
            entries: Vec::new(),
        }
    }
}
