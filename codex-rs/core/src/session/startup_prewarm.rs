//! Background model warmup shared by startup and idle-thread resume.
//! One scheduled task owns the prepared client session until the next regular
//! turn consumes it. The turn can skip a speculative request until the worker
//! commits to it. After that the turn awaits the same session and its continuation.
//! Shutdown and turn cancellation use the same handoff.
//! The worker captures warmup settings when it constructs its turn.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::OnceLock;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::Instant;

use tokio::sync::Notify;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tokio_util::task::AbortOnDropHandle;
use tracing::Instrument;
use tracing::Span;
use tracing::info;
use tracing::info_span;
use tracing::instrument;
use tracing::warn;

use crate::client::ModelClientSession;
use crate::responses_metadata::CodexResponsesRequestKind;
use crate::session::INITIAL_SUBMIT_ID;
use crate::session::RequestEffortUsage;
use crate::session::session::Session;
use crate::session::turn::build_prompt;
use crate::state::SessionState;
use codex_features::Feature;
use codex_otel::STARTUP_PREWARM_AGE_AT_FIRST_TURN_METRIC;
use codex_otel::STARTUP_PREWARM_DURATION_METRIC;
use codex_otel::SessionTelemetry;
use codex_otel::SpanLink;
use codex_protocol::error::CodexErr;
use codex_protocol::error::Result as CodexResult;
use codex_protocol::openai_models::ModelInfo;
use codex_protocol::openai_models::ToolMode;

#[derive(Debug)]
pub(crate) enum PrewarmInput {
    FreshChatgpt,
    Base,
    Explicit,
    History,
    Restoring(tokio::sync::oneshot::Receiver<()>),
}

impl PrewarmInput {
    fn as_str(&self) -> &'static str {
        match self {
            Self::FreshChatgpt | Self::Base | Self::Explicit => "base",
            Self::History => "history",
            Self::Restoring(_) => "restored_history",
        }
    }
}

/// Whether the session was eligible to prepare while idle.
pub(crate) enum PrewarmEligibility {
    Eligible,
    Ineligible,
}

/// A waiting turn is a hint, not a committed skip. An explicit caller can
/// still require the same worker's request without restarting its deadline.
#[derive(Default)]
pub(super) struct WarmupRequest {
    turn_waiting: AtomicBool,
    decision: OnceLock<WarmupDecision>,
    socket_only: Option<Notify>,
    base_consumer: Option<Notify>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum WarmupDecision {
    Send,
    Skip,
}

impl WarmupRequest {
    fn commit(&self, decision: WarmupDecision) -> WarmupDecision {
        *self.decision.get_or_init(|| decision)
    }
}

pub(crate) struct SessionStartupPrewarmHandle {
    task: AbortOnDropHandle<CodexResult<ModelClientSession>>,
    request: Arc<WarmupRequest>,
    started_at: Instant,
    timeout: Duration,
    producer_span_link: Option<SpanLink>,
}

pub(crate) enum SessionStartupPrewarmResolution {
    Cancelled,
    Ready(FirstTurnClient),
    Unavailable {
        status: &'static str,
        prewarm_duration: Option<Duration>,
    },
}

/// Only a committed socket-only warmup can be used after preparation starts.
/// A request (including pre-turn compaction) always takes the fully resolved client.
pub(crate) enum FirstTurnClient {
    Ready(Box<ModelClientSession>),
    Connecting(AbortOnDropHandle<SessionStartupPrewarmResolution>),
}

impl FirstTurnClient {
    #[instrument(level = "trace", skip_all)]
    pub(super) async fn ready(
        &mut self,
        session: &Session,
    ) -> CodexResult<&mut ModelClientSession> {
        loop {
            let handle = match self {
                Self::Ready(client) => return Ok(client),
                Self::Connecting(handle) => handle,
            };
            *self = match handle.await? {
                SessionStartupPrewarmResolution::Ready(client) => client,
                SessionStartupPrewarmResolution::Cancelled => return Err(CodexErr::TurnAborted),
                SessionStartupPrewarmResolution::Unavailable { .. } => {
                    Self::Ready(Box::new(session.services.inference().client.new_session()))
                }
            };
        }
    }
}

impl SessionStartupPrewarmHandle {
    pub(super) fn new(
        task: JoinHandle<CodexResult<ModelClientSession>>,
        request: Arc<WarmupRequest>,
        started_at: Instant,
        timeout: Duration,
        producer_span_link: Option<SpanLink>,
    ) -> Self {
        Self {
            task: AbortOnDropHandle::new(task),
            request,
            started_at,
            timeout,
            producer_span_link,
        }
    }

    pub(crate) async fn abort(self) {
        self.task.abort();
        let _ = self.task.await;
    }

    #[instrument(name = "startup_prewarm.resolve", level = "info", skip_all)]
    async fn resolve(
        self,
        session_telemetry: &SessionTelemetry,
        cancellation_token: &CancellationToken,
    ) -> SessionStartupPrewarmResolution {
        let resolve_started_at = Instant::now();
        let Self {
            mut task,
            request: _,
            started_at,
            timeout,
            producer_span_link,
        } = self;
        let age_at_first_turn = started_at.elapsed();
        let remaining = timeout.saturating_sub(age_at_first_turn);
        if let Some(producer_span_link) = producer_span_link {
            producer_span_link.add_to(&Span::current());
        }

        let resolution = if task.is_finished() {
            Self::resolution_from_join_result(task.await, started_at)
        } else {
            match tokio::select! {
                _ = cancellation_token.cancelled() => None,
                result = tokio::time::timeout(remaining, &mut task) => Some(result),
            } {
                Some(Ok(result)) => Self::resolution_from_join_result(result, started_at),
                Some(Err(_elapsed)) => {
                    task.abort();
                    info!("startup websocket prewarm timed out before the first turn could use it");
                    SessionStartupPrewarmResolution::Unavailable {
                        status: "timed_out",
                        prewarm_duration: Some(started_at.elapsed()),
                    }
                }
                None => {
                    task.abort();
                    session_telemetry.record_startup_phase(
                        "startup_prewarm_resolve",
                        resolve_started_at.elapsed(),
                        Some("cancelled"),
                    );
                    session_telemetry.record_duration(
                        STARTUP_PREWARM_AGE_AT_FIRST_TURN_METRIC,
                        age_at_first_turn,
                        &[("status", "cancelled")],
                    );
                    session_telemetry.record_duration(
                        STARTUP_PREWARM_DURATION_METRIC,
                        started_at.elapsed(),
                        &[("status", "cancelled")],
                    );
                    return SessionStartupPrewarmResolution::Cancelled;
                }
            }
        };
        let status = match &resolution {
            SessionStartupPrewarmResolution::Cancelled => "cancelled",
            SessionStartupPrewarmResolution::Ready(_) => "ready",
            SessionStartupPrewarmResolution::Unavailable { status, .. } => status,
        };
        session_telemetry.record_startup_phase(
            "startup_prewarm_resolve",
            resolve_started_at.elapsed(),
            Some(status),
        );

        match resolution {
            SessionStartupPrewarmResolution::Cancelled => {
                SessionStartupPrewarmResolution::Cancelled
            }
            SessionStartupPrewarmResolution::Ready(prewarmed_session) => {
                session_telemetry.record_duration(
                    STARTUP_PREWARM_AGE_AT_FIRST_TURN_METRIC,
                    age_at_first_turn,
                    &[("status", "consumed")],
                );
                SessionStartupPrewarmResolution::Ready(prewarmed_session)
            }
            SessionStartupPrewarmResolution::Unavailable {
                status,
                prewarm_duration,
            } => {
                session_telemetry.record_duration(
                    STARTUP_PREWARM_AGE_AT_FIRST_TURN_METRIC,
                    age_at_first_turn,
                    &[("status", status)],
                );
                if let Some(prewarm_duration) = prewarm_duration {
                    session_telemetry.record_duration(
                        STARTUP_PREWARM_DURATION_METRIC,
                        prewarm_duration,
                        &[("status", status)],
                    );
                }
                SessionStartupPrewarmResolution::Unavailable {
                    status,
                    prewarm_duration,
                }
            }
        }
    }

    fn resolution_from_join_result(
        result: std::result::Result<CodexResult<ModelClientSession>, tokio::task::JoinError>,
        started_at: Instant,
    ) -> SessionStartupPrewarmResolution {
        match result {
            Ok(Ok(session)) if !session.is_websocket_generation_active() => {
                SessionStartupPrewarmResolution::Unavailable {
                    status: "stale",
                    prewarm_duration: None,
                }
            }
            Ok(Ok(prewarmed_session)) => SessionStartupPrewarmResolution::Ready(
                FirstTurnClient::Ready(Box::new(prewarmed_session)),
            ),
            Ok(Err(err)) => {
                warn!("startup websocket prewarm setup failed: {err:#}");
                SessionStartupPrewarmResolution::Unavailable {
                    status: "failed",
                    prewarm_duration: None,
                }
            }
            Err(err) => {
                warn!("startup websocket prewarm setup join failed: {err}");
                SessionStartupPrewarmResolution::Unavailable {
                    status: "join_failed",
                    prewarm_duration: Some(started_at.elapsed()),
                }
            }
        }
    }
}

impl Session {
    pub(crate) async fn schedule_startup_prewarm(
        self: &Arc<Self>,
        input: PrewarmInput,
    ) -> PrewarmEligibility {
        let websocket_connect_timeout = self.provider().await.websocket_connect_timeout();
        let mut state = self.state.lock().await;
        if crate::external_runtime::is_native_model(
            state
                .session_configuration
                .step_settings
                .collaboration_mode
                .model(),
        ) {
            return PrewarmEligibility::Ineligible;
        }
        // Publish the warmup before another turn can be admitted. No network work
        // or awaits occur while these guards are held.
        let Ok(active_turn) = self.active_turn.try_lock() else {
            return PrewarmEligibility::Ineligible;
        };
        if active_turn.is_some() || self.shutting_down.is_cancelled() {
            return PrewarmEligibility::Ineligible;
        }
        self.schedule_model_startup_prewarm(&mut state, input, websocket_connect_timeout);
        PrewarmEligibility::Eligible
    }

    fn schedule_model_startup_prewarm(
        self: &Arc<Self>,
        state: &mut SessionState,
        input: PrewarmInput,
        websocket_connect_timeout: Duration,
    ) {
        let explicit = matches!(input, PrewarmInput::Explicit | PrewarmInput::History);
        if let Some(prewarm) = &state.startup_prewarm
            && !prewarm.task.is_finished()
            && (!explicit || prewarm.request.commit(WarmupDecision::Send) == WarmupDecision::Send)
        {
            return;
        }
        let previous = state.startup_prewarm.take();

        if self.features.enabled(Feature::CodeModePrewarm)
            && self.services.code_mode_service.is_available()
            && self
                .services
                .thread_extension_data
                .get::<ModelInfo>()
                .is_none_or(|model| {
                    crate::tools::requested_tool_mode(&self.features, &model) != ToolMode::Direct
                })
        {
            let session = Arc::clone(self);
            tokio::spawn(async move {
                if session.services.code_mode_service.session().await.is_err() {
                    warn!("code-mode host startup prewarm failed");
                }
            });
        }

        let Some(websocket_generation) = self
            .services
            .inference()
            .client
            .active_websocket_generation()
        else {
            // Without websocket prewarm, resolve auth once so Agent Identity bootstrap can
            // register or engage this session's bearer fallback before the first user request.
            let model_client = self.services.inference().client.clone();
            tokio::spawn(async move {
                if let Err(err) = model_client.prewarm_auth().await {
                    warn!("startup auth prewarm failed: {err:#}");
                }
            });
            return;
        };

        let session_telemetry = self.services.session_telemetry.clone();
        let started_at = Instant::now();
        let startup_prewarm_session = Arc::clone(self);
        let input_label = input.as_str();
        let prewarm_span = info_span!(
            "startup_prewarm",
            otel.name = "startup_prewarm",
            thread.id = %self.thread_id(),
            prewarm.input = input_label,
        );
        // Capture before or_current() can substitute the startup request span.
        let producer_span_link = SpanLink::capture(&prewarm_span);
        let request = Arc::new(WarmupRequest {
            socket_only: matches!(input, PrewarmInput::FreshChatgpt).then(Notify::new),
            base_consumer: matches!(input, PrewarmInput::Base).then(Notify::new),
            ..Default::default()
        });
        if explicit {
            request.commit(WarmupDecision::Send);
        }
        let worker_request = Arc::clone(&request);
        let startup_prewarm = tokio::spawn(
            async move {
                // An explicit call can arrive after a skip was decided but before the
                // worker exited. Return its socket to the cache before checking for reuse.
                if let Some(previous) = previous {
                    drop(previous.task.await);
                }
                let client_session = startup_prewarm_session
                    .services
                    .inference()
                    .client
                    .new_session_with_websocket_generation(Some(websocket_generation));
                let result = schedule_startup_prewarm_inner(
                    startup_prewarm_session,
                    client_session,
                    input,
                    &worker_request,
                )
                .await;
                let status = if result.is_ok() { "ready" } else { "failed" };
                session_telemetry.record_startup_phase(
                    "startup_prewarm_total",
                    started_at.elapsed(),
                    Some(status),
                );
                session_telemetry.record_duration(
                    STARTUP_PREWARM_DURATION_METRIC,
                    started_at.elapsed(),
                    &[("status", status), ("input", input_label)],
                );
                result
            }
            .instrument(prewarm_span.or_current()),
        );
        state.set_session_startup_prewarm(SessionStartupPrewarmHandle::new(
            startup_prewarm,
            request,
            started_at,
            websocket_connect_timeout,
            producer_span_link,
        ));
    }

    /// Signal demand before lifecycle callbacks, but leave ownership here until they
    /// succeed so an interrupted callback cannot drop an in-flight warmup.
    #[tracing::instrument(level = "trace", skip_all)]
    pub(crate) async fn claim_startup_prewarm_for_regular_turn(&self) {
        if let Some(prewarm) = &self.state.lock().await.startup_prewarm {
            prewarm
                .request
                .turn_waiting
                .store(/*val*/ true, Ordering::Relaxed);
            tracing::debug!(
                name: "codex.startup_prewarm.claimed",
                "regular turn claimed the startup prewarm"
            );
        }
    }

    #[tracing::instrument(level = "trace", skip_all)]
    pub(crate) async fn consume_startup_prewarm_for_regular_turn(
        &self,
        cancellation_token: &CancellationToken,
    ) -> SessionStartupPrewarmResolution {
        let Some(startup_prewarm) = self.take_session_startup_prewarm().await else {
            return SessionStartupPrewarmResolution::Unavailable {
                status: "not_scheduled",
                prewarm_duration: None,
            };
        };
        let request = Arc::clone(&startup_prewarm.request);
        let telemetry = &self.services.session_telemetry;
        if let Some(socket_only) = &request.socket_only
            && !startup_prewarm.task.is_finished()
            && request.decision.get().is_none()
        {
            // Keep the original deadline and cancellation active while the turn
            // prepares input. The turn owns both tasks through the resolver.
            let telemetry = telemetry.clone();
            let cancellation = cancellation_token.clone();
            let mut resolver = AbortOnDropHandle::new(tokio::spawn(async move {
                startup_prewarm.resolve(&telemetry, &cancellation).await
            }));
            let result = tokio::select! {
                biased;
                result = &mut resolver => result,
                () = socket_only.notified() => {
                    // The turn exclusively owns a worker that was not upgraded
                    // by an explicit caller before the handoff.
                    request.commit(WarmupDecision::Skip);
                    return SessionStartupPrewarmResolution::Ready(FirstTurnClient::Connecting(resolver));
                }
            };
            return result.unwrap_or_else(|err| {
                warn!("startup prewarm resolver failed: {err:#}");
                SessionStartupPrewarmResolution::Unavailable {
                    status: "join_failed",
                    prewarm_duration: None,
                }
            });
        }
        if let Some(consumer) = &request.base_consumer {
            consumer.notify_one();
        }
        startup_prewarm.resolve(telemetry, cancellation_token).await
    }
}

async fn schedule_startup_prewarm_inner(
    session: Arc<Session>,
    mut client_session: ModelClientSession,
    input: PrewarmInput,
    request: &WarmupRequest,
) -> CodexResult<ModelClientSession> {
    if !client_session.is_websocket_generation_active() {
        return Ok(client_session);
    }
    let prewarm_started_at = Instant::now();
    let websocket_ready = client_session.is_websocket_prewarmed().await;
    // Count the decision before preparation can fail; fresh clients also need prewarm.
    session.services.session_telemetry.counter(
        "codex.startup_prewarm.websocket_check",
        /*inc*/ 1,
        &[
            (
                "outcome",
                if websocket_ready {
                    "ready"
                } else {
                    "needs_prewarm"
                },
            ),
            ("input", input.as_str()),
        ],
    );
    if websocket_ready {
        return Ok(client_session);
    }
    let startup_turn_context = session
        .new_startup_prewarm_turn_with_sub_id(INITIAL_SUBMIT_ID.to_owned())
        .await;
    startup_turn_context.session_telemetry.record_startup_phase(
        "startup_prewarm_create_turn_context",
        prewarm_started_at.elapsed(),
        /*status*/ None,
    );
    let startup_cancellation_token = CancellationToken::new();
    let preconnect_model_info = Arc::clone(startup_turn_context.model_info());
    // Warmup uses the same child routing rule as request capture.
    let preconnect_service_tier = if session.uses_inherited_service_tier(&startup_turn_context) {
        crate::agent::child_config::select_subagent_service_tier(
            &startup_turn_context.config,
            &preconnect_model_info,
            startup_turn_context
                .initial_settings
                .effective_reasoning_effort()
                .as_ref(),
            crate::session::get_service_tier(
                crate::agent::host::service_tier(
                    &session,
                    startup_turn_context.initial_settings.service_tier.clone(),
                )
                .await,
                &session.features(),
                &preconnect_model_info,
            ),
        )
        .map_err(codex_protocol::error::CodexErr::InvalidRequest)?
    } else {
        startup_turn_context.initial_settings.service_tier.clone()
    };
    // The handshake precedes tool capture; attach the finalized step metadata to the warmup.
    let (window_id, window_number, context_window_id) = session.current_window().await;
    let mut handshake_metadata = startup_turn_context
        .turn_metadata_state
        .to_responses_metadata(
            session.installation_id.clone(),
            window_id,
            CodexResponsesRequestKind::Prewarm,
        );
    crate::turn_metadata::ExecutionMetadata::from_settings(&startup_turn_context.initial_settings)
        .apply_to(&mut handshake_metadata);
    let handshake_metadata =
        session.with_window_and_fork_metadata(handshake_metadata, window_number, context_window_id);
    // Start the handshake with the expected route while capturing tools.
    let fresh_chatgpt = request.socket_only.is_some();
    let loaded_history = matches!(input, PrewarmInput::History);
    // Authentication can yield before the network dial. Keep CPU-heavy cached tool
    // capture from blocking the next handshake poll on the same task.
    let telemetry = startup_turn_context.session_telemetry.clone();
    let preconnect = async move {
        client_session
            .preconnect_websocket(
                &preconnect_model_info,
                preconnect_service_tier,
                &telemetry,
                &handshake_metadata,
            )
            .await?;
        Ok::<_, CodexErr>(client_session)
    };
    let (mut client_session, prompt) = tokio::try_join!(
        async {
            if fresh_chatgpt {
                AbortOnDropHandle::new(tokio::spawn(preconnect.in_current_span())).await?
            } else {
                preconnect.await
            }
        },
        async {
            // Restoration can change settings and the context window. Only the handshake
            // may use their provisional values.
            let prompt_context = if let PrewarmInput::Restoring(ready) = input {
                ready.await.map_err(|_| {
                    CodexErr::Fatal(
                        "thread initialization ended before history was restored".into(),
                    )
                })?;
                session
                    .new_startup_prewarm_turn_with_sub_id(INITIAL_SUBMIT_ID.to_owned())
                    .await
            } else {
                Arc::clone(&startup_turn_context)
            };
            let built_tools_started_at = Instant::now();
            let prepare = session
                .capture_step_context(Arc::clone(&prompt_context), &startup_cancellation_token);
            tokio::pin!(prepare);
            let step_context = if let Some(consumer) = &request.base_consumer
                && prompt_context.provider.runtime_auth().is_none()
            {
                tokio::select! {
                    biased;
                    () = consumer.notified() => {
                        if request.commit(WarmupDecision::Skip) == WarmupDecision::Skip {
                            return Ok(None);
                        }
                        prepare.await?
                    }
                    step = &mut prepare => step?,
                }
            } else {
                prepare.await?
            };
            startup_turn_context.session_telemetry.record_startup_phase(
                "startup_prewarm_build_tools",
                built_tools_started_at.elapsed(),
                /*status*/ None,
            );
            let provider = &step_context.turn.provider;
            let info = provider.info();
            let socket_only = fresh_chatgpt
                && provider.runtime_auth().is_none()
                && info.is_openai()
                && codex_model_provider::provider_uses_first_party_auth_path(info)
                && info.base_url.as_deref().is_none_or(|url| {
                    url.trim_end_matches('/') == codex_model_provider::CHATGPT_CODEX_BASE_URL
                })
                && session
                    .current_window_uses_incremental_tools(&step_context)
                    .await;
            if socket_only && let Some(ready) = &request.socket_only {
                // Signal eligibility only. An idle worker can still be upgraded
                // by an explicit caller until its handshake completes.
                ready.notify_one();
            }
            Ok(Some((step_context, socket_only)))
        },
    )?;
    let Some((step_context, socket_only)) = prompt else {
        tracing::debug!("skipping speculative tool capture for a waiting turn");
        return Ok(client_session);
    };
    // A foreground compaction may have replaced this generation while tools loaded.
    if !client_session.is_websocket_generation_active() {
        return Ok(client_session);
    }
    // A speculative request must not lock request-only models to manual
    // effort before System1 sees the task. Keep the connected socket.
    if step_context.turn.provider.runtime_auth().is_none()
        && session.system1_enabled(step_context.turn.config.system1.enabled)
        && !session.request_supports_updates(&step_context.settings)
        && session.system1_model_eligible(
            &step_context.turn.config.system1,
            &step_context.settings.model_info,
            &step_context.turn.session_source,
        )
        && request.commit(WarmupDecision::Skip) == WarmupDecision::Skip
    {
        return Ok(client_session);
    }
    if socket_only && request.commit(WarmupDecision::Skip) == WarmupDecision::Skip {
        session
            .reasoning_effort_for_request(&step_context.settings, RequestEffortUsage::Sampling)
            .await;
        tracing::debug!("skipping empty startup request after websocket preconnect");
        return Ok(client_session);
    }

    let build_prompt_started_at = Instant::now();
    let prompt_input = if loaded_history {
        let snapshot = session.clone_history().await;
        let durations = Arc::clone(&snapshot.file_audio_durations);
        let mut history = snapshot
            .for_prompt(
                &step_context.settings.model_info.input_modalities,
                session.services.image_store.as_ref(),
            )
            .await;
        if crate::compact_audio::proactive_trimming_enabled(&step_context.turn)
            && crate::compact_audio::applies(
                &step_context.turn,
                &step_context.settings.model_info.input_modalities,
            )
            && crate::compact_audio::request_exceeds_budget(&history, &durations)
        {
            return Ok(client_session);
        }
        session
            .services
            .executed_tool_calls
            .attach_to_prompt(&mut history, &mut HashMap::new());
        history
    } else {
        Vec::new()
    };
    let provider = &step_context.turn.provider;
    let mut startup_prompt = build_prompt(
        prompt_input,
        &step_context,
        session.top_level_instructions(&step_context).await,
    );
    startup_prompt.base_instructions.provenance = None;
    startup_turn_context.session_telemetry.record_startup_phase(
        "startup_prewarm_build_prompt",
        build_prompt_started_at.elapsed(),
        /*status*/ None,
    );
    // Tool discovery may have updated Responses Lite metadata since the eager handshake.
    let responses_metadata = session
        .responses_metadata(step_context.as_ref(), CodexResponsesRequestKind::Prewarm)
        .await;
    // A turn arriving after this point waits for completion on the same socket.
    // Runtime admission and history uploads are never speculative.
    if startup_prompt.input.is_empty()
        && provider.runtime_auth().is_none()
        && client_session.is_websocket_generation_active()
        && request.turn_waiting.load(Ordering::Relaxed)
        && request.commit(WarmupDecision::Skip) == WarmupDecision::Skip
    {
        tracing::debug!("skipping unsent startup request for a waiting turn");
        return Ok(client_session);
    }
    // A skipped warmup must leave the first real request free to set the effort baseline.
    let effort = session
        .reasoning_effort_for_request(&step_context.settings, RequestEffortUsage::Sampling)
        .await;
    let websocket_warmup_started_at = Instant::now();
    client_session
        .prewarm_websocket(
            &Arc::new(startup_prompt),
            &step_context.settings.model_info,
            &step_context.session_telemetry,
            effort,
            step_context.settings.reasoning_summary,
            step_context.settings.service_tier.clone(),
            &responses_metadata,
        )
        .await?;
    startup_turn_context.session_telemetry.record_startup_phase(
        "startup_prewarm_websocket_warmup",
        websocket_warmup_started_at.elapsed(),
        /*status*/ None,
    );
    Ok(client_session)
}

#[cfg(test)]
#[path = "startup_prewarm_tests.rs"]
mod tests;
