mod scheduler;

use std::collections::HashMap;
use std::panic::AssertUnwindSafe;
use std::panic::catch_unwind;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::PoisonError;
use std::thread;

use self::scheduler::Activity;
use self::scheduler::Collection;
use self::scheduler::Placement;
use super::CompletionState;
use super::PendingRuntimeMode;
use super::RuntimeCommand;
use super::RuntimeControlCommand;
use super::RuntimeEvent;
use super::RuntimeEventSender;
use super::RuntimeState;
use super::globals;
use super::module_loader;
use super::timers;
use crate::TaskFailureHandler;
use crate::session_runtime::CreateCellRequest;
use crate::session_runtime::StoredValues;
use crate::v8_init::ensure_v8_initialized;
use futures::FutureExt;
use futures::StreamExt;
use futures::stream::FuturesUnordered;
use tokio::sync::mpsc;

const COLLECT_EXTERNAL_BYTES: usize = 512 * 1024;
const RECYCLE_HEAP_BYTES: usize = 24 * 1024 * 1024;

/// An isolate may serve another cell by the time the actor cleans up. Do not
/// let the actor retain the isolate's raw, indefinitely valid termination handle.
pub(crate) struct TerminateHandle {
    placement: Placement,
    state: Arc<Mutex<Termination>>,
    commands: mpsc::UnboundedSender<RuntimeCommand>,
    controls: mpsc::UnboundedSender<RuntimeControlCommand>,
}

#[derive(Default)]
enum Termination {
    #[default]
    Starting,
    InJs(v8::IsolateHandle),
    Parked,
    Requested,
    Interrupted,
    Finished,
}

impl TerminateHandle {
    pub(crate) fn queued_at(&self) -> Option<tokio::time::Instant> {
        match self.placement {
            Placement::Exclusive => None,
            Placement::Handoff(start) => Some(start),
            Placement::Shared { queued_at } => queued_at,
        }
    }

    pub(crate) fn cancel(&self, events: &mut super::RuntimeEventReceiver) {
        self.terminate_execution();
        // No JS is active or can start after Requested. Drain existing
        // output without waiting for another realm to finish a callback.
        if matches!(self.placement, Placement::Shared { .. })
            && matches!(
                *self.state.lock().unwrap_or_else(PoisonError::into_inner),
                Termination::Requested
            )
        {
            match events {
                super::RuntimeEventReceiver::Legacy(rx) => rx.close(),
                super::RuntimeEventReceiver::Bounded(rx) => rx.close(),
            }
        }
    }

    #[tracing::instrument(skip_all)]
    pub(crate) async fn wait_for_cleanup(&self) {
        // The command channel reports closure before draining its payloads.
        // The control receiver drops only after the command receiver returns.
        self.controls.closed().await;
    }

    pub(crate) fn terminate_execution(&self) -> bool {
        {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            *state = match &*state {
                Termination::InJs(isolate) => {
                    isolate.terminate_execution();
                    Termination::Interrupted
                }
                Termination::Starting | Termination::Parked => Termination::Requested,
                Termination::Requested | Termination::Interrupted | Termination::Finished => {
                    return false;
                }
            };
        }
        if matches!(self.placement, Placement::Handoff(_)) {
            scheduler::cancel_queued(&self.state);
        }
        let _ = self.commands.send(RuntimeCommand::Terminate);
        let _ = self.controls.send(RuntimeControlCommand::Terminate);
        true
    }
}

impl Drop for TerminateHandle {
    fn drop(&mut self) {
        self.terminate_execution();
    }
}

struct RuntimeJob {
    request: CreateCellRequest,
    stored_values: StoredValues,
    events: RuntimeEventSender,
    commands: mpsc::UnboundedReceiver<RuntimeCommand>,
    command_tx: mpsc::UnboundedSender<RuntimeCommand>,
    pending_mode: PendingRuntimeMode,
    termination: Arc<Mutex<Termination>>,
    task_failure_handler: Option<TaskFailureHandler>,
    tokio: tokio::runtime::Handle,
    // Fields drop in declaration order. Keep this last and never close it
    // explicitly: its drop signals completion to wait_for_cleanup.
    controls: mpsc::UnboundedReceiver<RuntimeControlCommand>,
}

pub(crate) fn spawn_runtime(
    scheduling_key: Arc<()>,
    stored_values: StoredValues,
    request: CreateCellRequest,
    events: impl Into<RuntimeEventSender>,
    pending_mode: PendingRuntimeMode,
    task_failure_handler: Option<TaskFailureHandler>,
) -> Result<
    (
        mpsc::UnboundedSender<RuntimeCommand>,
        mpsc::UnboundedSender<RuntimeControlCommand>,
        TerminateHandle,
    ),
    String,
> {
    let (command_tx, commands) = mpsc::unbounded_channel();
    let (control_tx, controls) = mpsc::unbounded_channel();
    let state = Arc::default();
    let job = RuntimeJob {
        request,
        stored_values,
        events: events.into(),
        commands,
        command_tx: command_tx.clone(),
        pending_mode,
        termination: Arc::clone(&state),
        task_failure_handler,
        tokio: tokio::runtime::Handle::current(),
        controls,
    };

    let terminate = TerminateHandle {
        placement: scheduler::dispatch(scheduling_key, job)?,
        state,
        commands: command_tx.clone(),
        controls: control_tx.clone(),
    };
    Ok((command_tx, control_tx, terminate))
}

fn worker_loop(first: RuntimeJob, mut receiver: mpsc::UnboundedReceiver<RuntimeJob>) {
    let id = thread::current().id();
    let mut isolate = None;
    // These futures own V8 globals and never leave this thread. Declare them
    // after the isolate so unwind also drops their handles first.
    let mut parked = FuturesUnordered::new();
    let mut live_heap = 0;
    let mut live_external = 0;
    let mut next = Some(first);
    let mut warm = None;
    loop {
        let (mut cell, command) = if let Some(job) = next.take() {
            (Cell::new(job), None)
        } else {
            let pending = parked.len();
            futures::executor::block_on(async {
                let mut ready = std::pin::pin!(async {
                    tokio::select! {
                        Some(ready) = parked.next(), if !parked.is_empty() => ready,
                        Some(job) = receiver.recv() => (Cell::new(job), None),
                    }
                });
                // A tool response or another admitted job may already be
                // ready. Publish a blocked worker only after polling both.
                if let Some(next) = ready.as_mut().now_or_never() {
                    return next;
                }
                scheduler::blocked(id, pending);
                let next = ready.await;
                scheduler::resumed(id);
                next
            })
        };
        let events = cell.job.events.clone();
        let failure = cell.job.task_failure_handler.clone();
        let result = supervise_runtime(&events, failure, || {
            let current = match &mut isolate {
                Some(current) => current,
                None => isolate.insert(new_isolate()?),
            };
            if cell.context.is_none() {
                cell.context = warm.take();
            }
            cell.step(current, command)
        });
        let mut termination = cell
            .job
            .termination
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if matches!(result, Some(Ok(CompletionState::Pending)))
            && matches!(*termination, Termination::InJs(_))
        {
            *termination = Termination::Parked;
            drop(termination);
            parked.push(cell.wait());
            continue;
        }
        let stopped = std::mem::replace(&mut *termination, Termination::Finished);
        drop(termination);
        let requested = matches!(stopped, Termination::Requested);
        let interrupted = matches!(stopped, Termination::Interrupted);
        let (writes, exited, external_bytes) = match cell.state.take() {
            Some(state) => {
                if !state.pending_tool_calls.is_empty() {
                    // A callback can already be sending when we close the queue.
                    // Drain through the last in-flight send, not just ready messages.
                    cell.job.commands.close();
                    while cell.job.commands.blocking_recv().is_some() {}
                }
                (
                    // A cancelled cell sends no result. Drop its writes before
                    // signalling cleanup, not when the idle worker wakes up.
                    if requested {
                        HashMap::new()
                    } else {
                        state.stored_value_writes
                    },
                    state.exit_requested,
                    state.external_bytes,
                )
            }
            None => (HashMap::new(), false, 0),
        };
        drop(cell);
        let mut heap_growth = 0;
        let mut collect = false;
        if let Some(current) = isolate.as_mut() {
            let stats = current.get_heap_statistics();
            let reset = result.is_none() || interrupted || exited;
            let oversized = stats
                .used_heap_size()
                .saturating_add(stats.external_memory())
                > RECYCLE_HEAP_BYTES;
            // Charge growth over the last collection, not the live buffers
            // of parked cells. Once they drain, reclaim the full footprint.
            if parked.is_empty() {
                live_heap = 0;
                live_external = 0;
            }
            heap_growth = stats.used_heap_size().saturating_sub(live_heap);
            collect =
                stats.external_memory().saturating_sub(live_external) >= COLLECT_EXTERNAL_BYTES;
            if reset {
                current.cancel_terminate_execution();
                collect = true;
            }
            // Absolute size is a retirement policy, not pressure: parked
            // contexts can legitimately keep more than this much alive.
            if parked.is_empty() && (reset || oversized) {
                isolate = None;
            }
        }
        let (activity, collection) = scheduler::finish(
            id,
            scheduler::Pressure {
                heap_growth,
                collect,
                large_reply: external_bytes >= COLLECT_EXTERNAL_BYTES,
                has_isolate: isolate.is_some(),
            },
        );
        if !requested && let Some(result) = result {
            let error_text = match result {
                Ok(CompletionState::Completed { error_text }) => error_text,
                Ok(CompletionState::Pending) => Some("JavaScript execution terminated".to_string()),
                Err(error) => Some(error),
            };
            let _ = events.blocking_send(RuntimeEvent::Result {
                stored_value_writes: writes,
                error_text: error_text.filter(|_| !exited),
            });
        }
        // A cancelled cell has no Result; close its stream after cleanup.
        let cancelled_events = requested.then_some(events);
        if matches!(activity, Activity::Retire) {
            return;
        }

        if collection != Collection::Skip
            && let Some(current) = isolate.as_mut()
        {
            // A large tool response can leave several times its wire size
            // in parsed objects. Reclaim it fully once the last realm drains.
            if collection == Collection::Full {
                current.low_memory_notification();
            } else {
                current.memory_pressure_notification(v8::MemoryPressureLevel::Critical);
            }
            if !parked.is_empty() {
                let live = current.get_heap_statistics();
                live_heap = live.used_heap_size();
                live_external = live.external_memory();
            }
        }
        drop(cancelled_events);
        if matches!(activity, Activity::Idle) {
            warm = isolate
                .as_mut()
                .and_then(|current| fresh_context(current).ok());
            next = scheduler::wait_idle(id, &mut receiver, collection, || {
                warm = None;
                if let Some(current) = isolate.as_mut() {
                    current.low_memory_notification();
                }
            });
            if next.is_none() {
                return;
            }
        }
    }
}

pub(super) fn supervise_runtime<T>(
    events: &RuntimeEventSender,
    task_failure_handler: Option<TaskFailureHandler>,
    runtime: impl FnOnce() -> T,
) -> Option<T> {
    match catch_unwind(AssertUnwindSafe(runtime)) {
        Ok(result) => Some(result),
        Err(_) => {
            if let Some(handler) = task_failure_handler {
                handler("code-mode V8 runtime thread panicked".to_string());
            }
            let _ = events.blocking_send(RuntimeEvent::ThreadPanicked);
            None
        }
    }
}

fn new_isolate() -> Result<v8::OwnedIsolate, String> {
    ensure_v8_initialized()?;
    let mut isolate = v8::Isolate::new(v8::CreateParams::default());
    isolate.set_host_import_module_dynamically_callback(module_loader::dynamic_import_callback);
    Ok(isolate)
}

fn fresh_context(isolate: &mut v8::OwnedIsolate) -> Result<v8::Global<v8::Context>, String> {
    v8::scope!(let scope, isolate);
    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);
    globals::install_globals(scope)?;
    Ok(v8::Global::new(scope, context))
}

// Park only persistent handles, never an entered context, a scope or an
// isolate-wide callback slot. A command re-enters exactly its own realm.
struct Cell {
    context: Option<v8::Global<v8::Context>>,
    promise: Option<v8::Global<v8::Promise>>,
    queue: Option<v8::MicrotaskQueueHandle>,
    state: Option<RuntimeState>,
    // Release the realm and its state before signaling job cleanup.
    job: RuntimeJob,
}

impl Cell {
    fn new(job: RuntimeJob) -> Self {
        Self {
            job,
            context: None,
            promise: None,
            queue: None,
            state: None,
        }
    }

    #[tracing::instrument(skip_all)]
    async fn wait(mut self) -> (Self, Option<RuntimeCommand>) {
        let job = &mut self.job;
        let command = loop {
            match job.commands.try_recv() {
                Ok(command) => break Some(command),
                Err(mpsc::error::TryRecvError::Disconnected) => break None,
                Err(mpsc::error::TryRecvError::Empty) => {}
            }
            let _ = job.events.blocking_send(RuntimeEvent::Pending);
            match job.pending_mode {
                #[cfg(test)]
                PendingRuntimeMode::Continue => break job.commands.recv().await,
                PendingRuntimeMode::PauseUntilResumed => match job.controls.recv().await {
                    Some(RuntimeControlCommand::Continue) => break job.commands.recv().await,
                    Some(RuntimeControlCommand::Resume) => continue,
                    Some(RuntimeControlCommand::Terminate) | None => break None,
                },
            }
        };
        let command = command.unwrap_or(RuntimeCommand::Terminate);
        (self, Some(command))
    }

    fn step(
        &mut self,
        isolate: &mut v8::OwnedIsolate,
        command: Option<RuntimeCommand>,
    ) -> Result<CompletionState, String> {
        let job = &mut self.job;
        let _tokio = job.tokio.enter();
        let context = match &mut self.context {
            Some(context) => context,
            None => self.context.insert(fresh_context(isolate)?),
        };
        let queue = self
            .queue
            .get_or_insert_with(|| v8::MicrotaskQueue::new(isolate, v8::MicrotasksPolicy::Auto));
        {
            let mut termination = job
                .termination
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if matches!(*termination, Termination::Requested)
                || matches!(command, Some(RuntimeCommand::Terminate))
            {
                *termination = Termination::Requested;
                return Ok(CompletionState::Pending);
            }
            *termination = Termination::InJs(isolate.thread_safe_handle());
        }
        v8::scope!(let scope, isolate);
        let context = v8::Local::new(scope, &*context);
        let default_queue = context
            .get_microtask_queue()
            .ok_or("V8 context has no default microtask queue")?;
        context.set_microtask_queue(queue);
        let result = {
            let scope = &mut v8::ContextScope::new(scope, context);
            scope.set_slot(self.state.take().unwrap_or_else(|| RuntimeState {
                event_tx: job.events.clone(),
                pending_tool_calls: HashMap::new(),
                pending_timeouts: HashMap::new(),
                stored_values: std::mem::take(&mut job.stored_values),
                stored_value_writes: HashMap::new(),
                enabled_tools: std::mem::take(&mut job.request.enabled_tools),
                next_tool_call_id: 1,
                next_timeout_id: 1,
                tool_call_id: std::mem::take(&mut job.request.tool_call_id),
                runtime_command_tx: job.command_tx.clone(),
                exit_requested: false,
                external_bytes: 0,
            }));
            let result = catch_unwind(AssertUnwindSafe(|| {
                match command {
                    None => {
                        let _ = job.events.blocking_send(RuntimeEvent::Started);
                        globals::run_tool_preloads(scope, job.request.tool_preloads)?;
                        self.promise =
                            module_loader::evaluate_main_module(scope, &job.request.source)?;
                    }
                    Some(RuntimeCommand::ToolResponse { id, result }) => {
                        module_loader::resolve_tool_response(scope, &id, Ok(result))?
                    }
                    Some(RuntimeCommand::ToolError { id, error_text }) => {
                        module_loader::resolve_tool_response(scope, &id, Err(error_text))?
                    }
                    Some(RuntimeCommand::TimeoutFired { id }) => {
                        timers::invoke_timeout_callback(scope, id)?
                    }
                    Some(RuntimeCommand::ObservePendingFrontier) => {}
                    Some(RuntimeCommand::Terminate) => unreachable!(),
                }
                Ok(module_loader::completion_state(
                    scope,
                    self.promise.as_ref(),
                ))
            }));
            self.state = scope.remove_slot::<RuntimeState>();
            result
        };
        context.set_microtask_queue(default_queue);
        result.unwrap_or_else(|panic| std::panic::resume_unwind(panic))
    }
}
