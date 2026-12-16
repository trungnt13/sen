use std::collections::HashMap;
use std::collections::VecDeque;
use std::panic::AssertUnwindSafe;
use std::panic::catch_unwind;
use std::sync::Arc;
use std::sync::Mutex;
use std::thread;
use std::time::Duration;
use std::time::Instant;

use super::CompletionState;
use super::PendingRuntimeMode;
use super::RuntimeCommand;
use super::RuntimeControlCommand;
use super::RuntimeEvent;
use super::RuntimeEventSender;
use super::RuntimeState;
use super::admission::Admission;
use super::admission::Lane;
use super::globals;
use super::module_loader;
use super::next_runtime_command;
use super::timers;
use crate::TaskFailureHandler;
use crate::session_runtime::CreateCellRequest;
use crate::session_runtime::StoredValues;
use crate::v8_init::ensure_v8_initialized;
use futures::FutureExt;
use futures::StreamExt;
use futures::stream::FuturesUnordered;
use tokio::sync::mpsc;

static POOL: Mutex<Pool> = Mutex::new(Pool {
    last_session: None,
    workers: Vec::new(),
    backlog: VecDeque::new(),
});
const HANDOFF_LIMIT: Duration = Duration::from_millis(/*millis*/ 8);
const WARM_WORKERS: usize = 4;
const MAX_SHARED_CELLS: usize = 16;
const IDLE_GC_DELAY: Duration = Duration::from_millis(/*millis*/ 300);
const IDLE_RETIRE_DELAY: Duration = Duration::from_secs(/*secs*/ 30);

// A worker may take an unstarted job only after its last realm has
// drained. Handoff, timeout and cancellation remove it under the same lock.
struct Pool {
    last_session: Option<Arc<()>>,
    workers: Vec<Worker>,
    backlog: VecDeque<RuntimeJob>,
}

impl Pool {
    fn worker_mut(&mut self, id: thread::ThreadId) -> &mut Worker {
        self.workers
            .iter_mut()
            .find(|w| w.thread.id() == id)
            .unwrap()
    }

    fn take_queued(&mut self, token: &Arc<Mutex<Termination>>) -> Option<RuntimeJob> {
        let index = self
            .backlog
            .iter()
            .position(|job| Arc::ptr_eq(&job.termination, token))?;
        self.backlog.remove(index)
    }

    // Start the oldest waiter immediately when no worker can make progress.
    fn ensure_progress(&mut self) {
        if self.backlog.is_empty() || self.workers.iter().any(|w| !w.blocked) {
            return;
        }
        while let Some(job) = self.backlog.pop_front() {
            if self.start_exclusive(job) {
                break;
            }
        }
    }

    fn start_exclusive(&mut self, job: RuntimeJob) -> bool {
        let events = job.events.clone();
        let Err(error) = start_worker(&mut self.workers, job, Lane::Exclusive) else {
            return true;
        };
        // No worker has run this job, so its channel is still empty.
        let result = RuntimeEvent::Result {
            stored_value_writes: HashMap::new(),
            error_text: Some(error),
        };
        match events {
            RuntimeEventSender::Legacy(tx) => {
                let _ = tx.send(result);
            }
            RuntimeEventSender::Bounded(tx) => {
                let _ = tx.try_send(result);
            }
        }
        false
    }
}

struct Worker {
    thread: thread::Thread,
    sender: mpsc::UnboundedSender<RuntimeJob>,
    // Includes newly admitted jobs, running JS and parked cells.
    live: usize,
    // All live cells are waiting on commands; no jobs are in the inbox.
    blocked: bool,
    // A worker publishes its result before reclaiming memory and
    // constructing the next realm. Prefer one already prepared.
    preparation: Preparation,
    missed_warmups: u8,
    lane: Lane,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Preparation {
    Ready,
    Warming,
    Collecting,
}

const COLLECT_HEAP_BYTES: usize = 2 * 1024 * 1024;
const COLLECT_EXTERNAL_BYTES: usize = 512 * 1024;
const RECYCLE_HEAP_BYTES: usize = 24 * 1024 * 1024;

/// An isolate may serve another cell by the time the actor cleans up. Do not
/// let the actor retain the isolate's raw, indefinitely valid termination handle.
pub(crate) struct TerminateHandle {
    pub(crate) queued_at: Option<tokio::time::Instant>,
    shared: bool,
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
    pub(crate) fn cancel(&self, events: &mut super::RuntimeEventReceiver) {
        self.terminate_execution();
        // No JS is active or can start after Requested. Drain existing
        // output without waiting for another realm to finish a callback.
        if self.shared && matches!(*self.state.lock().unwrap(), Termination::Requested) {
            match events {
                super::RuntimeEventReceiver::Legacy(rx) => rx.close(),
                super::RuntimeEventReceiver::Bounded(rx) => rx.close(),
            }
        }
    }

    pub(crate) fn terminate_execution(&self) -> bool {
        {
            let mut state = self.state.lock().unwrap();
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
        if self.queued_at.is_some() && !self.shared {
            let _ = POOL.lock().unwrap().take_queued(&self.state);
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
    controls: mpsc::UnboundedReceiver<RuntimeControlCommand>,
    command_tx: mpsc::UnboundedSender<RuntimeCommand>,
    pending_mode: PendingRuntimeMode,
    termination: Arc<Mutex<Termination>>,
    task_failure_handler: Option<TaskFailureHandler>,
    tokio: tokio::runtime::Handle,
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
    let mut terminate = TerminateHandle {
        queued_at: None,
        shared: false,
        state: Arc::default(),
        commands: command_tx.clone(),
        controls: control_tx.clone(),
    };
    let mut job = RuntimeJob {
        request,
        stored_values,
        events: events.into(),
        commands,
        controls,
        command_tx: command_tx.clone(),
        pending_mode,
        termination: Arc::clone(&terminate.state),
        task_failure_handler,
        tokio: tokio::runtime::Handle::current(),
    };
    let mut pool = POOL.lock().unwrap();
    // Skip parsing only if we can dispatch under the same lock. During
    // cleanup a worker can look idle while an older job awaits handoff.
    let active = pool.workers.iter().filter(|w| w.live > 0);
    let busy = active.clone().count();
    let contended = busy >= 2
        && (busy == pool.workers.len()
            || (busy >= WARM_WORKERS && active.filter(|w| w.lane != Lane::Exclusive).count() < 2));
    let admission = if contended || !pool.backlog.is_empty() {
        drop(pool);
        let admission = super::admission::classify(&job.request);
        pool = POOL.lock().unwrap();
        admission
    } else {
        Admission::Immediate
    };
    let lane = match admission {
        Admission::Share(lane) => lane,
        Admission::Immediate | Admission::Handoff => Lane::Exclusive,
    };
    terminate.shared = lane != Lane::Exclusive;
    pool.workers.retain(|worker| !worker.sender.is_closed());
    // A parked realm cannot hand off its isolate until an external event.
    // Preserve FIFO during cleanup, even after the last runnable cell exits.
    let join_queue = matches!(admission, Admission::Handoff) && !pool.backlog.is_empty();
    let can_wait = join_queue
        || (matches!(admission, Admission::Handoff)
            && pool.workers.len() >= WARM_WORKERS
            && pool.workers.iter().any(|w| w.live > 0 && !w.blocked));
    // Only overlap warmup across distinct callers. One fast session
    // (even with idle sessions open) should not keep two isolates alive.
    let switched = pool
        .last_session
        .as_ref()
        .is_some_and(|last| !Arc::ptr_eq(last, &scheduling_key));
    pool.last_session = Some(scheduling_key);
    let workers = &mut pool.workers;
    // Separate explicit yields from foreground work. Collecting a
    // heap full of parked realms can stall unrelated short calls.
    let multiplex =
        terminate.shared && workers.iter().filter(|w| w.live > 0).count() >= WARM_WORKERS;
    let expand = switched
        && workers.len() == 1
        && workers[0].missed_warmups >= 2
        && workers[0].preparation != Preparation::Ready;
    if !join_queue
        && let Some(worker) = workers
            .iter_mut()
            .filter(|w| {
                (!expand && w.live == 0)
                    || (multiplex && w.lane == lane && w.live < MAX_SHARED_CELLS)
            })
            .min_by_key(|w| (w.live, w.preparation))
    {
        match worker.sender.send(job) {
            Ok(()) => {
                if worker.live == 0 {
                    worker.thread.unpark();
                } else {
                    terminate.queued_at = Some(tokio::time::Instant::now());
                }
                worker.blocked = false;
                worker.lane = lane;
                worker.live += 1;
                return Ok((command_tx, control_tx, terminate));
            }
            Err(error) => job = error.0,
        }
    }
    if can_wait {
        let start = tokio::time::Instant::now();
        terminate.queued_at = Some(start);
        let token = Arc::clone(&job.termination);
        pool.backlog.push_back(job);
        tokio::spawn(async move {
            tokio::time::sleep_until(start + HANDOFF_LIMIT).await;
            let mut pool = POOL.lock().unwrap();
            if let Some(job) = pool.take_queued(&token) {
                pool.start_exclusive(job);
            }
        });
    } else {
        start_worker(workers, job, lane)?;
    }
    Ok((command_tx, control_tx, terminate))
}

fn start_worker(workers: &mut Vec<Worker>, job: RuntimeJob, lane: Lane) -> Result<(), String> {
    let (sender, receiver) = mpsc::unbounded_channel();
    let handle = thread::Builder::new()
        .spawn(move || worker_loop(job, receiver))
        .map_err(|error| error.to_string())?;
    workers.push(Worker {
        thread: handle.thread().clone(),
        sender,
        live: 1,
        blocked: false,
        preparation: Preparation::Ready,
        missed_warmups: 0,
        lane,
    });
    Ok(())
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
                {
                    let mut pool = POOL.lock().unwrap();
                    let worker = pool.worker_mut(id);
                    worker.blocked = worker.live == pending;
                    pool.ensure_progress();
                }
                let next = ready.await;
                POOL.lock().unwrap().worker_mut(id).blocked = false;
                next
            })
        };
        let events = cell.job.events.clone();
        let failure = cell.job.task_failure_handler.clone();
        let result = supervise_runtime(&events, failure, || {
            if isolate.is_none() {
                isolate = Some(new_isolate()?);
            }
            if cell.context.is_none() {
                cell.context = warm.take();
            }
            cell.step(isolate.as_mut().unwrap(), command)
        });
        let mut termination = cell.job.termination.lock().unwrap();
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
            Some(state) => (
                state.stored_value_writes,
                state.exit_requested,
                state.external_bytes,
            ),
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
            collect = external_bytes >= COLLECT_EXTERNAL_BYTES
                || stats.external_memory().saturating_sub(live_external) >= COLLECT_EXTERNAL_BYTES;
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
        let (idle, retire, reclaim_large_reply) = {
            let mut pool = POOL.lock().unwrap();
            let workers = &mut pool.workers;
            // Bound aggregate garbage while exclusive turns expand the
            // pool. Don't charge parked cells for their surviving heap.
            let budget = if workers.len() > WARM_WORKERS {
                COLLECT_HEAP_BYTES / 4
            } else if workers.len() > 1 {
                COLLECT_HEAP_BYTES * 3 / 4
            } else {
                COLLECT_HEAP_BYTES
            };
            collect |= heap_growth >= budget;
            let worker = workers
                .iter_mut()
                .find(|worker| worker.thread.id() == id)
                .unwrap();
            worker.live -= 1;
            let idle = worker.live == 0;
            worker.preparation = if !idle || isolate.is_none() {
                Preparation::Ready
            } else if collect {
                Preparation::Collecting
            } else {
                Preparation::Warming
            };
            let retire = idle && workers.iter().filter(|w| w.live == 0).count() > WARM_WORKERS;
            if retire {
                workers.retain(|worker| worker.thread.id() != id);
            }
            let reclaim_large_reply =
                idle && workers.len() > WARM_WORKERS && external_bytes >= COLLECT_EXTERNAL_BYTES;
            (idle, retire, reclaim_large_reply)
        };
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
        if retire {
            return;
        }

        if collect && let Some(current) = isolate.as_mut() {
            // A large tool response can leave several times its wire size
            // in parsed objects. Reclaim it fully once the last realm drains.
            if reclaim_large_reply {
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
        if idle {
            warm = isolate
                .as_mut()
                .and_then(|current| fresh_context(current).ok());
            {
                let mut pool = POOL.lock().unwrap();
                let Pool {
                    workers, backlog, ..
                } = &mut *pool;
                let worker = workers.iter_mut().find(|w| w.thread.id() == id).unwrap();
                worker.preparation = Preparation::Ready;
                worker.missed_warmups = if worker.live > 0 && !collect {
                    worker.missed_warmups.saturating_add(1)
                } else {
                    0
                };
                // Do not claim a queued job before the previous result and
                // GC: the actor must still be able to cancel or time it out.
                if worker.live == 0
                    && let Some(job) = backlog.pop_front()
                {
                    worker.live = 1;
                    worker.lane = Lane::Exclusive;
                    next = Some(job);
                    continue;
                }
            }
            let start = Instant::now();
            for delay in [IDLE_GC_DELAY, IDLE_RETIRE_DELAY] {
                let deadline = start + delay;
                while receiver.is_empty() && Instant::now() < deadline {
                    thread::park_timeout(deadline.saturating_duration_since(Instant::now()));
                }
                let mut pool = POOL.lock().unwrap();
                let workers = &mut pool.workers;
                if !receiver.is_empty() {
                    break;
                }
                if workers.len() == 1 && delay == IDLE_GC_DELAY {
                    drop(pool);
                    warm = None;
                    if let Some(current) = isolate.as_mut() {
                        current.low_memory_notification();
                    }
                } else {
                    workers.retain(|worker| worker.thread.id() != id);
                    return;
                }
            }
            next = receiver.try_recv().ok();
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
    // Drop the command receiver last: the actor waits on it before
    // returning the active-cell permit after a parked cancellation.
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

    async fn wait(mut self) -> (Self, Option<RuntimeCommand>) {
        let command = next_runtime_command(
            &self.job.events,
            &mut self.job.commands,
            &mut self.job.controls,
            self.job.pending_mode,
        )
        .await
        .unwrap_or(RuntimeCommand::Terminate);
        (self, Some(command))
    }

    fn step(
        &mut self,
        isolate: &mut v8::OwnedIsolate,
        command: Option<RuntimeCommand>,
    ) -> Result<CompletionState, String> {
        let job = &mut self.job;
        let _tokio = job.tokio.enter();
        if self.context.is_none() {
            self.context = Some(fresh_context(isolate)?);
        }
        let queue = self
            .queue
            .get_or_insert_with(|| v8::MicrotaskQueue::new(isolate, v8::MicrotasksPolicy::Auto));
        {
            let mut termination = job.termination.lock().unwrap();
            if matches!(*termination, Termination::Requested)
                || matches!(command, Some(RuntimeCommand::Terminate))
            {
                *termination = Termination::Requested;
                return Ok(CompletionState::Pending);
            }
            *termination = Termination::InJs(isolate.thread_safe_handle());
        }
        v8::scope!(let scope, isolate);
        let context = v8::Local::new(scope, self.context.as_ref().unwrap());
        let default_queue = context.get_microtask_queue().unwrap();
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
