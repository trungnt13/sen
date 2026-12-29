use crate::ClaudeToolBatch;
use crate::ExternalTurnOutcome;
use crate::Prompt;
use crate::claude::ClaudeDriver;
use crate::claude::ClaudeOptions;
use crate::claude::ClaudeShutdown;
use crate::claude::IdleFrame;
use crate::claude::is_session_writes_lost;
use crate::claude_batch::post_tool_batch;
use crate::claude_batch::release_batch_hook;
use anyhow::Context;
use anyhow::Result;
use serde_json::Value;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use tokio::sync::mpsc;
use tokio::sync::oneshot;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

pub struct ClaudeContinuation {
    pub generation: u64,
    pub steering: Option<crate::SteeringSender>,
    pub admitted: oneshot::Sender<()>,
    pub superseded: CancellationToken,
    pub cancellation: CancellationToken,
    pub events: mpsc::Receiver<Value>,
    pub outcome: oneshot::Receiver<Result<ExternalTurnOutcome>>,
}

struct TurnRequest {
    prompt: Prompt,
    events: mpsc::Sender<Value>,
    cancel: CancellationToken,
    steering: Option<crate::SteeringReceiver>,
    batches: Option<mpsc::Sender<ClaudeToolBatch>>,
    before_write: Box<dyn FnOnce() -> Result<()> + Send + Sync>,
    reply: oneshot::Sender<Result<(ExternalTurnOutcome, u64)>>,
}

pub enum ClaudeEffortUpdate {
    InitialOrManual,
    PerTurn,
}

enum Request {
    Turn(TurnRequest),
    Effort(
        Option<String>,
        ClaudeEffortUpdate,
        oneshot::Sender<Result<bool>>,
    ),
    RetireIfIdle {
        cancellation: CancellationToken,
        checkpoint_confirmed: bool,
        projected: u64,
        reply: oneshot::Sender<Result<bool>>,
    },
    Shutdown(oneshot::Sender<Result<bool>>),
}

#[derive(Default)]
struct Snapshot {
    background_work: bool,
    transcript_uncertain: bool,
    per_turn_effort: bool,
    fork_point: Option<String>,
    diagnostics: Value,
}

type CheckpointInvalidator = Box<dyn Fn() -> Result<()> + Send + Sync>;

fn publish_snapshot(
    driver: &ClaudeDriver,
    snapshots: &watch::Sender<Snapshot>,
    checkpoint: &Mutex<Option<CheckpointInvalidator>>,
) {
    let checkpoint = checkpoint
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let newly_lost = driver.transcript_uncertain && !snapshots.borrow().transcript_uncertain;
    snapshots.send_replace(Snapshot {
        background_work: driver.has_background_work(),
        transcript_uncertain: driver.transcript_uncertain,
        per_turn_effort: driver.per_turn_effort_active == Some(true),
        fork_point: if driver.transcript_uncertain {
            None
        } else {
            driver.fork_point().map(str::to_owned)
        },
        diagnostics: driver.diagnostic_snapshot(),
    });
    if newly_lost
        && let Some(invalidate) = checkpoint.as_ref()
        && let Err(error) = invalidate()
    {
        tracing::warn!(%error, "could not invalidate the incomplete Claude transcript checkpoint");
    }
}

pub struct ClaudeRuntime {
    requests: mpsc::Sender<Request>,
    continuations: Option<mpsc::Receiver<ClaudeContinuation>>,
    snapshot: watch::Receiver<Snapshot>,
    mid_turn_delivery: watch::Receiver<bool>,
    context_rollover_enabled: bool,
    compaction_instructions: watch::Sender<Option<String>>,
    generation: Arc<AtomicU64>,
    checkpoint: Arc<Mutex<Option<CheckpointInvalidator>>>,
    projected: AtomicU64,
    completed_generation: u64,
    active_cancel: Arc<Mutex<Option<CancellationToken>>>,
    owner: JoinHandle<()>,
}

impl ClaudeRuntime {
    #[tracing::instrument(skip_all)]
    pub async fn spawn(options: ClaudeOptions) -> Result<Self> {
        let child = matches!(
            options.session_kind,
            crate::claude::ClaudeSessionKind::Child
        );
        let mut driver = ClaudeDriver::spawn(options).await?;
        let mid_turn_delivery = driver.subscribe_mid_turn_delivery();
        let context_rollover_enabled = driver.context_rollover_enabled;
        let compaction_instructions = driver.compaction_instructions.clone();
        let (requests, mut receiver) = mpsc::channel(/*buffer*/ 1);
        let (continuation_tx, continuations) = mpsc::channel(/*buffer*/ 1);
        let (snapshot_tx, snapshot) = watch::channel(Snapshot::default());
        let generation = Arc::new(AtomicU64::new(/*v*/ 0));
        let activity = Arc::clone(&generation);
        let checkpoint = Arc::new(Mutex::new(None::<CheckpointInvalidator>));
        let publication = Arc::clone(&checkpoint);
        let active_cancel = Arc::new(Mutex::new(None));
        let cancellation = Arc::clone(&active_cancel);
        let owner = tokio::spawn(async move {
            let mut shutdown = None;
            'owner: loop {
                let request = tokio::select! {
                    biased;
                    frame = driver.process.frames.recv() => {
                        let frame = match frame {
                            Some(Ok(frame)) => frame,
                            Some(Err(error)) if error.is::<crate::frames::StdoutClosed>() => break,
                            Some(Err(_)) | None => {
                                // The reader can no longer deliver a final lost-write notice.
                                driver.transcript_uncertain = true;
                                break;
                            }
                        };
                        if is_session_writes_lost(&frame) {
                            if driver.observe_session_frame(&frame).is_err() { break; }
                            publish_snapshot(&driver, &snapshot_tx, &publication);
                            continue;
                        }
                        if driver.tool_batch_hook_enabled() && let Some((id, _)) = post_tool_batch(&frame) {
                            if driver.observe_session_frame(&frame).is_err()
                                || release_batch_hook(&mut driver.process, id).await.is_err()
                            {
                                break;
                            }
                            continue;
                        }
                        match driver.compaction_hook(&frame).await {
                            Ok(true) => continue,
                            Ok(false) => {},
                            Err(error) => {
                                tracing::warn!(%error, "Claude compaction hook failed");
                                driver.transcript_uncertain = true;
                                break;
                            }
                        };
                        let generation = {
                            let publication = publication.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                            let kind = driver.idle_frame(&frame);
                            if !matches!(kind, IdleFrame::Metadata) && let Some(invalidate) = publication.as_ref()
                                && invalidate().is_err() { break; }
                            if driver.observe_session_frame(&frame).is_err() { break; }
                            snapshot_tx.send_modify(|snapshot| {
                                snapshot.background_work = driver.background_work;
                                snapshot.per_turn_effort = driver.per_turn_effort_active == Some(true);
                            });
                            if !matches!(kind, IdleFrame::Activity) { continue; }
                            activity.fetch_add(/*val*/ 1, Ordering::AcqRel) + 1
                        };
                        let (steering_tx, steering_rx) = crate::SteeringSender::channel();
                        let (events_tx, events) = mpsc::channel(/*buffer*/ 32);
                        let (outcome_tx, outcome) = oneshot::channel();
                        let (admitted, mut admission) = oneshot::channel();
                        let superseded = CancellationToken::new();
                        let cancel = CancellationToken::new();
                        if continuation_tx.send(ClaudeContinuation {
                            generation, steering: child.then_some(steering_tx), admitted, superseded: superseded.clone(), cancellation: cancel.clone(), events, outcome,
                        }).await.is_err() {
                            break;
                        }
                        driver.first_frame = Some(frame);
                        // A foreground task can win admission before the notification. In that
                        // case its real task envelope owns projection, but input waits for idle.
                        let foreground = loop {
                            tokio::select! {
                                biased;
                                admitted = &mut admission => {
                                    if admitted.is_err() { break 'owner; }
                                    break None;
                                },
                                request = receiver.recv() => match request {
                                    Some(Request::Turn(request)) => { superseded.cancel(); break Some(request) },
                                    Some(Request::Effort(_, _, reply)) => {
                                        let _ = reply.send(Err(crate::EffortRejected::ClaudeBusy.into()));
                                    },
                                    Some(Request::RetireIfIdle { reply, .. }) => {
                                        let _ = reply.send(Ok(false));
                                    },
                                    Some(Request::Shutdown(reply)) => {
                                        superseded.cancel();
                                        shutdown = Some((ClaudeShutdown::Normal, reply));
                                        break 'owner;
                                    },
                                    None => break 'owner,
                                },
                            }
                        };
                        let sink = foreground.as_ref().map_or(&events_tx, |request| &request.events);
                        let cancel = foreground.as_ref().map_or(cancel, |request| request.cancel.clone());
                        *cancellation.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(cancel.clone());
                        let result = driver.read_result(sink, cancel, "", child.then_some(steering_rx), /*batches*/ None).await;
                        *cancellation.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = None;
                        publish_snapshot(&driver, &snapshot_tx, &publication);
                        if let Some(request) = foreground {
                            if let Err(error) = result {
                                let _ = request.reply.send(Err(error));
                                break;
                            }
                            Request::Turn(request)
                        } else {
                            let failed = result.is_err();
                            let _ = outcome_tx.send(result);
                            if failed { break; }
                            continue;
                        }
                    }
                    request = receiver.recv() => match request {
                        Some(request) => request,
                        None => break,
                    },
                };
                match request {
                    Request::Turn(request) => {
                        if driver.transcript_uncertain {
                            let _ = request.reply.send(Err(anyhow::anyhow!(
                                "Claude could not save the full transcript; explicit recovery is required"
                            )));
                            break;
                        }
                        *cancellation
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner) =
                            Some(request.cancel.clone());
                        let result = driver
                            .run_turn(
                                &request.prompt,
                                request.events,
                                request.cancel,
                                request.steering,
                                request.batches,
                                request.before_write,
                            )
                            .await;
                        *cancellation
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
                        publish_snapshot(&driver, &snapshot_tx, &publication);
                        let failed = result.is_err();
                        let _ = request.reply.send(
                            result.map(|outcome| (outcome, activity.load(Ordering::Acquire))),
                        );
                        if failed {
                            break;
                        }
                    }
                    Request::Effort(effort, update, reply) => {
                        if driver.transcript_uncertain {
                            let _ = reply.send(Err(anyhow::anyhow!(
                                "Claude could not save the full transcript; explicit recovery is required"
                            )));
                            break;
                        }
                        if driver.has_background_work() {
                            let _ = reply.send(Err(crate::EffortRejected::ClaudeBusy.into()));
                            continue;
                        }
                        // The CLI can withdraw this capability while Decisions is in flight.
                        if matches!(update, ClaudeEffortUpdate::PerTurn)
                            && driver.per_turn_effort_active != Some(true)
                        {
                            let _ = reply.send(Ok(false));
                            continue;
                        }
                        // Mark the saved session uncertain only after admission, before writing.
                        let ready = publication
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .as_ref()
                            .map_or(Ok(()), |invalidate| invalidate());
                        if let Err(error) = ready {
                            let _ = reply.send(Err(error));
                            break;
                        }
                        let result = driver.set_effort(effort).await.map(|()| true);
                        let failed = result.is_err();
                        let _ = reply.send(result);
                        if failed {
                            break;
                        }
                    }
                    Request::RetireIfIdle {
                        cancellation,
                        checkpoint_confirmed,
                        projected,
                        reply,
                    } => {
                        if reply.is_closed() {
                            continue;
                        }
                        // Only the owner can publish an activity generation, and it won't
                        // resume frame publication after accepting retirement.
                        // On an otherwise idle owner, strict shutdown reports known transcript
                        // loss even when it already invalidated the checkpoint.
                        if projected != activity.load(Ordering::Acquire)
                            || !driver.can_retire_idle()
                            || (!checkpoint_confirmed && !driver.transcript_uncertain)
                            || cancellation.is_cancelled()
                        {
                            let _ = reply.send(Ok(false));
                            continue;
                        }
                        shutdown = Some((ClaudeShutdown::Retire, reply));
                        break;
                    }
                    Request::Shutdown(reply) => {
                        shutdown = Some((ClaudeShutdown::Normal, reply));
                        break;
                    }
                }
            }
            let (mode, reply) = match shutdown {
                Some((mode, reply)) => (mode, Some(reply)),
                None => (ClaudeShutdown::Normal, None),
            };
            let result = driver
                .shutdown(mode, |driver| {
                    publish_snapshot(driver, &snapshot_tx, &publication)
                })
                .await;
            publish_snapshot(&driver, &snapshot_tx, &publication);
            if let Some(reply) = reply {
                let _ = reply.send(result.map(|()| true));
            }
        });
        Ok(Self {
            requests,
            continuations: Some(continuations),
            snapshot,
            mid_turn_delivery,
            context_rollover_enabled,
            compaction_instructions,
            generation,
            checkpoint,
            projected: AtomicU64::new(/*v*/ 0),
            completed_generation: 0,
            active_cancel,
            owner,
        })
    }

    pub fn context_rollover_enabled(&self) -> bool {
        self.context_rollover_enabled
    }

    /// Keep the latest admitted SEN instructions, not text from Claude's summary.
    /// An empty snapshot means no AGENTS.md instructions are active.
    pub fn set_compaction_instructions(&self, instructions: String) {
        self.compaction_instructions
            .send_replace(Some(instructions));
    }

    pub fn take_continuations(&mut self) -> Option<mpsc::Receiver<ClaudeContinuation>> {
        self.continuations.take()
    }

    pub fn has_background_work(&self) -> bool {
        self.snapshot.borrow().background_work
    }

    pub fn has_unprojected_activity(&self) -> bool {
        self.projected.load(Ordering::Acquire) < self.generation.load(Ordering::Acquire)
    }

    pub fn set_checkpoint_invalidator(
        &self,
        invalidate: impl Fn() -> Result<()> + Send + Sync + 'static,
    ) {
        let mut checkpoint = self
            .checkpoint
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.snapshot.borrow().transcript_uncertain
            && let Err(error) = invalidate()
        {
            tracing::warn!(%error, "could not invalidate the incomplete Claude transcript checkpoint");
        }
        *checkpoint = Some(Box::new(invalidate));
    }

    pub fn commit_projection(
        &self,
        generation: u64,
        commit: impl FnOnce(bool, Option<String>) -> Result<()>,
    ) -> Result<()> {
        let _publication = self
            .checkpoint
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.projected.fetch_max(generation, Ordering::AcqRel);
        let snapshot = self.snapshot.borrow();
        commit(
            !snapshot.transcript_uncertain
                && !snapshot.background_work
                && !self.has_unprojected_activity(),
            snapshot.fork_point.clone(),
        )
    }

    pub fn completed_generation(&self) -> u64 {
        self.completed_generation
    }

    pub fn fork_point(&self) -> Option<String> {
        self.snapshot.borrow().fork_point.clone()
    }

    /// The native session, not the model name, determines whether effort
    /// changes can be appended without rewriting the prompt prefix.
    pub fn per_turn_effort_active(&self) -> bool {
        self.snapshot.borrow().per_turn_effort
    }

    pub fn subscribe_mid_turn_delivery(&self) -> watch::Receiver<bool> {
        self.mid_turn_delivery.clone()
    }

    pub fn diagnostic_snapshot(&self) -> Value {
        self.snapshot.borrow().diagnostics.clone()
    }

    #[tracing::instrument(skip_all)]
    pub async fn set_effort(
        &mut self,
        effort: Option<&str>,
        update: ClaudeEffortUpdate,
    ) -> Result<bool> {
        let (reply, result) = oneshot::channel();
        self.requests
            .send(Request::Effort(effort.map(str::to_owned), update, reply))
            .await
            .context("Claude owner stopped")?;
        result.await.context("Claude effort owner stopped")?
    }

    #[tracing::instrument(skip_all)]
    pub async fn run_turn(
        &mut self,
        prompt: &Prompt,
        events: mpsc::Sender<Value>,
        cancel: CancellationToken,
        steering: Option<crate::SteeringReceiver>,
        batches: Option<mpsc::Sender<ClaudeToolBatch>>,
        before_write: impl FnOnce() -> Result<()> + Send + Sync + 'static,
    ) -> Result<ExternalTurnOutcome> {
        let (reply, result) = oneshot::channel();
        self.requests
            .send(Request::Turn(TurnRequest {
                prompt: prompt.clone(),
                events,
                cancel,
                steering,
                batches,
                before_write: Box::new(before_write),
                reply,
            }))
            .await
            .context("Claude owner stopped")?;
        let (outcome, generation) = result.await.context("Claude turn owner stopped")??;
        self.completed_generation = generation;
        Ok(outcome)
    }

    /// Retire only if the owner has no work newer than SEN's last recorded projection.
    /// An unconfirmed checkpoint or a busy owner defers retirement; a retirement error
    /// requires recovery. An idle driver with a lost transcript reports a persistence error.
    #[tracing::instrument(skip_all)]
    pub async fn retire_if_idle(
        &mut self,
        checkpoint_confirmed: bool,
        cancellation: &CancellationToken,
    ) -> Result<bool> {
        let (reply, result) = oneshot::channel();
        self.requests
            .send(Request::RetireIfIdle {
                cancellation: cancellation.clone(),
                checkpoint_confirmed,
                projected: self.projected.load(Ordering::Acquire),
                reply,
            })
            .await
            .context("Claude owner stopped")?;
        match result.await {
            Ok(Ok(false)) => Ok(false),
            retired => {
                (&mut self.owner)
                    .await
                    .context("Claude owner task failed")?;
                retired.context("Claude retirement owner stopped")?
            }
        }
    }

    #[tracing::instrument(skip_all)]
    pub async fn shutdown(&mut self) -> Result<()> {
        if let Some(cancel) = self
            .active_cancel
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
        {
            cancel.cancel();
        }
        let (reply, result) = oneshot::channel();
        let requested = self.requests.send(Request::Shutdown(reply)).await.is_ok();
        (&mut self.owner)
            .await
            .context("Claude owner task failed")?;
        if requested {
            result.await.context("Claude shutdown owner stopped")??;
        }
        Ok(())
    }
}

impl Drop for ClaudeRuntime {
    fn drop(&mut self) {
        self.owner.abort();
    }
}
