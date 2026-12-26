use super::RuntimeLease;
use super::RuntimeProcess;
use super::events;
use crate::session::TurnInput;
use crate::session::session::Session;
use crate::session::turn_context::TurnContext;
use crate::state::TaskKind;
use crate::tasks::SessionTask;
use crate::tasks::SessionTaskResult;
use anyhow::Context;
use codex_external_runtime::ClaudeContinuation;
use codex_external_runtime::SteeringSender;
use codex_protocol::openai_models::NativeRuntime;
use codex_protocol::turn_input::TurnInputSubmission;
use std::sync::Arc;
use tokio::sync::mpsc;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;
use tokio_util::sync::DropGuard;
use tracing::Instrument;

pub(super) fn listen(session: &Arc<Session>, mut receiver: mpsc::Receiver<ClaudeContinuation>) {
    let weak = Arc::downgrade(session);
    let listener = tokio::spawn(async move {
        while let Some(continuation) = receiver.recv().await {
            let Some(session) = weak.upgrade() else {
                break;
            };
            start(&session, continuation).await;
        }
    });
    *session
        .external_runtime
        .continuation_listener
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(listener);
}

/// Start native background work only after the current turn releases its slot.
#[tracing::instrument(skip_all)]
async fn start(session: &Arc<Session>, continuation: ClaudeContinuation) {
    let _admission = tokio::select! {
        permit = session.external_runtime.continuation_admission.acquire() => match permit {
            Ok(permit) => permit,
            Err(_) => return,
        },
        _ = continuation.superseded.cancelled() => return,
    };
    let Some(_extension) = session.services.extensions.admit_turn_start() else {
        return;
    };
    let reservation = loop {
        let finished = session.external_runtime.turn_finished.notified();
        tokio::pin!(finished);
        finished.as_mut().enable();
        let detached = {
            let mut active = session.active_turn.lock().await;
            if continuation.superseded.is_cancelled() || session.turn_starts_closed() {
                return;
            }
            if active.is_none() {
                // A hard abort empties the active turn before it releases the runtime
                // lease and decides whether to preserve the process.
                let slots = session.worker_slots();
                if slots.is_released() {
                    let turn = active.get_or_insert_with(crate::state::ActiveTurn::default);
                    break Arc::clone(&turn.turn_state);
                }
                Some(slots)
            } else {
                None
            }
        };
        tokio::select! {
            _ = async {
                match detached {
                    Some(slots) => slots.wait_for_release().await,
                    None => finished.await,
                }
            } => {},
            _ = continuation.superseded.cancelled() => return,
        }
    };
    let turn = session
        .new_turn_with_default_settings(uuid::Uuid::new_v4().to_string(), Default::default())
        .await;
    turn.turn_metadata_state
        .set_turn_trigger("native_background".to_owned());
    let result = session
        .register_task(
            turn,
            Vec::new(),
            NativeContinuationTask(continuation),
            Some(&reservation),
        )
        .await;
    if matches!(result, TurnInputSubmission::NotSubmitted { .. }) {
        session.clear_taskless_turn(&reservation).await;
    }
}

struct NativeContinuationTask(ClaudeContinuation);

impl SessionTask for NativeContinuationTask {
    fn kind(&self) -> TaskKind {
        TaskKind::Regular
    }
    fn span_name(&self) -> &'static str {
        "native_continuation"
    }

    #[tracing::instrument(skip_all)]
    async fn run(
        self,
        session: Arc<Session>,
        ctx: Arc<TurnContext>,
        _input: Vec<TurnInput>,
        cancellation_token: CancellationToken,
    ) -> SessionTaskResult {
        super::run_turn_start(session, ctx, Vec::new(), cancellation_token, Some(self.0)).await
    }
}

#[tracing::instrument(skip_all)]
pub(super) async fn run(
    session: &Arc<Session>,
    turn: &Arc<TurnContext>,
    mut continuation: ClaudeContinuation,
    cancellation: &CancellationToken,
) -> anyhow::Result<Option<String>> {
    let mut lease = RuntimeLease::take(&session.external_runtime)?;
    let runtime = lease
        .runtime
        .as_mut()
        .context("native continuation lost its runtime")?;
    runtime.foreground_idle = false;
    runtime.checkpoint.in_flight = true;
    runtime.checkpoint.fork_point = None;
    runtime
        .linkage
        .save(&runtime.checkpoint, &runtime.checkpoint_path)?;
    if let Some(window) = runtime.checkpoint.auto_compact_window {
        turn.extension_data
            .insert(super::context::ClaudeReminderWindow(window));
    }
    let step = session
        .capture_speculative_step_context(Arc::clone(turn), cancellation)
        .await?;
    runtime
        .bridge
        .set_turn(Arc::clone(session), Arc::clone(&step), cancellation.clone())
        .await?;
    let mut capabilities = match &runtime.runtime {
        RuntimeProcess::Claude(process) => {
            super::context::publish_claude_compaction_instructions(process, &step);
            process.subscribe_mid_turn_delivery()
        }
        RuntimeProcess::Cursor(_) | RuntimeProcess::Agy(_) => {
            anyhow::bail!("Claude continuation attached to a different runtime")
        }
    };
    continuation
        .admitted
        .send(())
        .map_err(|_| anyhow::anyhow!("native continuation owner stopped"))?;
    let mut stream = events::MessageStream::default();
    stream.activity.server = NativeRuntime::ClaudeCode.id();
    let mut last_message = None;
    let mut cancelled = false;
    let (mut activity, mut pending_activity) = session
        .subscribe_input_activity(|ctx| ctx.same_execution(turn))
        .await;

    let result = loop {
        tokio::select! {
            biased;
            _ = cancellation.cancelled(), if !cancelled => {
                cancelled = true;
                continuation.cancellation.cancel();
            },
            result = &mut continuation.outcome => break result.context("native continuation owner stopped")?,
            _ = async {
                if pending_activity.is_some() { return; }
                let _ = activity.changed().await;
            }, if continuation.steering.as_ref().is_some_and(SteeringSender::is_ready)
                && *capabilities.borrow() && !cancelled && !turn.reset_pending() => {
                pending_activity = None;
                if let Some(steering) = continuation.steering.as_ref() {
                    submit_steering(session, turn, &mut runtime.checkpoint, (&runtime.linkage,
                        &runtime.checkpoint_path), runtime.page_context, steering, &mut stream, cancellation).await?;
                }
            },
            changed = capabilities.changed(), if continuation.steering.is_some() => {
                if changed.is_err() { continuation.steering = None; }
            },

            frame = continuation.events.recv() => {
                if let Some(frame) = frame
                    && let Some(text) = super::record_frame(NativeRuntime::ClaudeCode, session, turn,
                        &frame, &mut stream).await? { last_message = Some(text); }
            }
        }
    };
    while let Ok(frame) = continuation.events.try_recv() {
        if let Some(text) = super::record_frame(
            NativeRuntime::ClaudeCode,
            session,
            turn,
            &frame,
            &mut stream,
        )
        .await?
        {
            last_message = Some(text);
        }
    }
    stream.activity.close(session, turn).await?;
    runtime.bridge.clear_turn(result.as_ref().ok()).await?;
    let outcome = result?;
    if outcome.result.is_some()
        || outcome.interrupted
        || outcome.failure.is_some()
        || !stream.claude_steering_starts.is_empty()
    {
        let final_answer = super::complete_response(
            session,
            turn,
            runtime,
            NativeRuntime::ClaudeCode,
            stream,
            outcome,
            Some(continuation.generation),
        )
        .await?;
        last_message = final_answer.or(last_message);
    } else {
        session.flush_rollout().await?;
        super::save_reconciled_checkpoint(
            runtime,
            Some(continuation.generation),
            /*successful*/ true,
        )?;
    }
    let reset =
        super::context::reset_if_requested(session, &step, &mut lease, cancellation).await?;
    drop(lease);
    if cancellation.is_cancelled() {
        return Err(super::ConfirmedInterrupt.into());
    }
    // A stop after the idle checkpoint must not discard a reusable native process.
    let pending = session
        .take_for_sampling(turn)
        .await
        .map_err(|_| super::ConfirmedInterrupt)?;
    if reset || !pending.is_empty() {
        let mut pending = super::materialize_native_inputs(session, turn, pending);
        return super::run_conversation(session, turn, &mut pending, cancellation).await;
    }
    Ok(last_message)
}

/// Skills and capabilities loading for queued user input. The input stays queued
/// until they are ready, so ending the turn first delivers it with the next prompt.
pub(super) struct SelectionLoad {
    input: Vec<TurnInput>,
    context: oneshot::Receiver<super::context::PreparedContext>,
    _cancel: DropGuard,
}

impl SelectionLoad {
    /// Loading can wait for an MCP server or the user. Run it outside the turn's
    /// event loop, which must keep reading Claude.
    fn start(
        session: &Arc<Session>,
        turn: &Arc<TurnContext>,
        input: Vec<TurnInput>,
        cancellation: &CancellationToken,
    ) -> Self {
        let (loaded, context) = oneshot::channel();
        let cancellation = cancellation.child_token();
        let load = Self {
            input: input.clone(),
            context,
            _cancel: cancellation.clone().drop_guard(),
        };
        let (session, turn) = (Arc::clone(session), Arc::clone(turn));
        tokio::spawn(
            async move {
                match super::context::capture(
                    &session,
                    turn,
                    &input,
                    /*restored_role*/ None,
                    &cancellation,
                )
                .await
                {
                    Ok(context) => {
                        if loaded.send(context).is_ok() {
                            session.input_queue.notify_mailbox();
                        }
                    }
                    Err(error) => {
                        tracing::warn!(%error, "Claude queued input waits for the turn to end");
                    }
                }
            }
            .in_current_span(),
        );
        load
    }
}

#[tracing::instrument(skip_all)]
pub(super) async fn submit_steering(
    session: &Arc<Session>,
    turn: &Arc<TurnContext>,
    checkpoint: &mut super::Checkpoint,
    (linkage, path): (&super::Linkage, &std::path::Path),
    page_context: codex_config::PageContextPolicy,
    steering: &SteeringSender,
    stream: &mut events::MessageStream,
    cancellation: &CancellationToken,
) -> anyhow::Result<()> {
    let settings = &turn.initial_settings;
    let load = &mut stream.steer_selections;
    let selections = load.as_mut().and_then(|load| load.context.try_recv().ok());
    let loaded = load.as_ref().filter(|_| selections.is_some());
    let (reservation, pending) = match session
        .take_for_native_steering(turn, loaded.map(|load| load.input.as_slice()), || {
            steering.reserve()
        })
        .await
    {
        Ok(Some(taken)) => taken,
        // The runtime stopped accepting input. The next prompt loads it again.
        Ok(None) => return Ok(()),
        Err(input) => {
            // A failed load is not retried. Its input keeps waiting for the turn to end.
            if load.as_ref().is_none_or(|load| load.input != input) {
                *load = Some(SelectionLoad::start(session, turn, input, cancellation));
            }
            return Ok(());
        }
    };
    *load = None;
    if pending.is_empty() {
        return Ok(());
    }
    let mut pending = super::materialize_native_inputs(session, turn, pending);
    if page_context != codex_config::PageContextPolicy::Inherit {
        let history = session.clone_history().await;
        super::input::filter_page_context(&mut pending, page_context, history.raw_items());
    }
    let warn = async |message| {
        session
            .send_event(
                turn,
                codex_protocol::protocol::EventMsg::Warning(
                    codex_protocol::protocol::WarningEvent { message },
                ),
            )
            .await;
    };
    super::input::normalize_selections(&mut pending);
    match super::input::prepare_input(&mut pending) {
        Ok(0) => {}
        Ok(_) => {
            warn("Encrypted SEN input was ignored; the user prompt is preserved.".to_owned()).await
        }
        Err(error) => {
            warn(format!("Claude queued input was rejected: {error}")).await;
            return Ok(());
        }
    }
    if pending.is_empty() {
        return Ok(());
    }
    let history = session.clone_history().await;
    let injections = selections.iter().flat_map(|loaded| &loaded.injections);
    let messages = super::input_messages(history.raw_items().chain(injections))?;
    drop(history);
    // Stop can leave several unread steers for the next prompt. Validate both
    // this frame and the combined suffix before either enters durable history.
    let starts = &mut stream.claude_steering_starts;
    let unread = session
        .external_runtime
        .queued_input_count
        .load(std::sync::atomic::Ordering::SeqCst);
    let suffix = starts.get(starts.len().saturating_sub(unread));
    for start in std::iter::once(checkpoint.input_count).chain(suffix.copied()) {
        if let Err(error) = super::validate_pending_prompt(
            session,
            &messages[start..],
            &pending,
            /*boundary*/ None,
            codex_external_runtime::validate_claude_prompt,
        ) {
            warn(format!("Claude queued input was rejected: {error}")).await;
            return Ok(());
        }
    }
    drop(messages);
    super::context::record_system1_inputs(session, turn, &pending);
    if let Some(selections) = selections {
        selections.record_injections(session).await;
    }
    for item in pending {
        super::record_pending_input(
            session,
            turn,
            &settings.model_info,
            item,
            codex_thread_store::PersistContext::TurnStart,
        )
        .await?;
    }
    let messages = super::input_messages(session.clone_history().await.raw_items())?;
    let prompt = super::prompt_content(&messages[checkpoint.input_count..])?;
    starts.push(checkpoint.input_count);
    checkpoint.input_count = messages.len();
    drop(messages);
    session.flush_rollout().await?;
    linkage.save(checkpoint, path)?;
    session
        .external_runtime
        .queued_input_count
        .fetch_add(/*val*/ 1, std::sync::atomic::Ordering::SeqCst);
    // Stop can close the receiver during persistence. Reconcile this reservation
    // against the owner's final submitted count before marking the checkpoint clean.
    let _ = reservation.send(prompt);
    // A later ASM wait must not block Claude from absorbing input already queued natively.
    session.input_queue.notify_mailbox();
    Ok(())
}
