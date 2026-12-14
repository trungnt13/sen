use std::collections::HashMap;
use std::collections::VecDeque;
use std::panic::AssertUnwindSafe;
use std::panic::catch_unwind;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::Weak;
use std::sync::atomic::AtomicU8;
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;
use std::time::Instant;

use super::PendingRuntimeMode;
use super::RuntimeCommand;
use super::RuntimeControlCommand;
use super::RuntimeEvent;
use super::RuntimeEventSender;
use super::RuntimeState;
use super::globals;
use super::module_loader;
use super::run_runtime;
use crate::TaskFailureHandler;
use crate::session_runtime::CreateCellRequest;
use crate::session_runtime::StoredValues;
use crate::session_runtime::ToolCatalog;
use crate::v8_init::ensure_v8_initialized;

const MAX_IDLE_WORKERS: usize = 4;
const MAX_BURST_WORKERS: usize = 64;
const BURST_DELAY: Duration = Duration::from_millis(/*millis*/ 32);
const IDLE_GC_DELAY: Duration = Duration::from_millis(/*millis*/ 300);
const IDLE_RETIRE_DELAY: Duration = Duration::from_secs(/*secs*/ 30);
const IDLE: u8 = 0;
const BUSY: u8 = 1;
const RETIRING: u8 = 2;

static IDLE_WORKERS: Mutex<VecDeque<Weak<WorkerSlot>>> = Mutex::new(VecDeque::new());
const COLLECT_HEAP_BYTES: usize = 1152 * 1024;
const COLLECT_EXTERNAL_BYTES: usize = 512 * 1024;
const COLLECT_INTERVAL_CELLS: usize = 16;
const RECYCLE_HEAP_BYTES: usize = 24 * 1024 * 1024;

// A large reply can occupy both the wire buffer and a materialized JS
// tree. Give those allocations priority over speculative worker retention.
static LAST_LARGE_RESULT: Mutex<Option<Instant>> = Mutex::new(None);

pub(super) fn note_result(bytes: usize) {
    if option_env!("ASM_BUILD_VARIANT") == Some("x86-64-v3-pgo") && bytes >= COLLECT_EXTERNAL_BYTES
    {
        *LAST_LARGE_RESULT.lock().unwrap() = Some(Instant::now());
    }
}

pub(crate) fn recent_large_result() -> bool {
    option_env!("ASM_BUILD_VARIANT") == Some("x86-64-v3-pgo")
        && LAST_LARGE_RESULT
            .lock()
            .unwrap()
            .is_some_and(|last| last.elapsed() < IDLE_GC_DELAY)
}

/// A session's private V8 workers. Each isolate serves only one live cell.
#[derive(Default)]
pub(crate) struct RuntimeWorker(Mutex<Vec<Arc<WorkerSlot>>>);

struct WorkerSlot {
    sender: mpsc::Sender<WorkerMessage>,
    state: AtomicU8,
}

enum WorkerMessage {
    Run(RuntimeJob),
    Retire,
}

/// An isolate may serve another cell by the time the actor cleans up. Do not
/// let the actor retain the isolate's raw, indefinitely valid termination handle.
pub(crate) struct TerminateHandle {
    state: Arc<Mutex<Termination>>,
    commands: mpsc::Sender<RuntimeCommand>,
    controls: mpsc::Sender<RuntimeControlCommand>,
}

#[derive(Default)]
pub(super) enum Termination {
    #[default]
    Starting,
    InJs(v8::IsolateHandle),
    Parked,
    Requested,
    Interrupted,
    Finished,
}

impl TerminateHandle {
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
    commands: mpsc::Receiver<RuntimeCommand>,
    controls: mpsc::Receiver<RuntimeControlCommand>,
    command_tx: mpsc::Sender<RuntimeCommand>,
    pending_mode: PendingRuntimeMode,
    termination: Arc<Mutex<Termination>>,
    task_failure_handler: Option<TaskFailureHandler>,
    tokio: tokio::runtime::Handle,
}

pub(crate) fn spawn_runtime(
    worker: &RuntimeWorker,
    stored_values: StoredValues,
    request: CreateCellRequest,
    events: impl Into<RuntimeEventSender>,
    pending_mode: PendingRuntimeMode,
    task_failure_handler: Option<TaskFailureHandler>,
) -> Result<
    (
        mpsc::Sender<RuntimeCommand>,
        mpsc::Sender<RuntimeControlCommand>,
        TerminateHandle,
    ),
    String,
> {
    let (command_tx, commands) = mpsc::channel();
    let (control_tx, controls) = mpsc::channel();
    let terminate = TerminateHandle {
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
    let mut slots = worker.0.lock().unwrap();
    slots.retain(|worker| worker.state.load(Ordering::Acquire) != RETIRING);
    for worker in &*slots {
        if worker
            .state
            .compare_exchange(IDLE, BUSY, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            match worker.sender.send(WorkerMessage::Run(job)) {
                Ok(()) => return Ok((command_tx, control_tx, terminate)),
                Err(mpsc::SendError(WorkerMessage::Run(returned))) => {
                    worker.state.store(RETIRING, Ordering::Release);
                    job = returned;
                }
                Err(mpsc::SendError(WorkerMessage::Retire)) => unreachable!(),
            }
        }
    }
    slots.retain(|worker| worker.state.load(Ordering::Acquire) != RETIRING);
    if slots.len() >= MAX_IDLE_WORKERS {
        drop(slots);
        thread::Builder::new()
            .spawn(move || worker_loop(job, None))
            .map_err(|error| error.to_string())?;
        return Ok((command_tx, control_tx, terminate));
    }
    let (sender, receiver) = mpsc::channel();
    let worker = Arc::new(WorkerSlot {
        sender,
        state: AtomicU8::new(BUSY),
    });
    let worker_ref = Arc::downgrade(&worker);
    thread::Builder::new()
        .spawn(move || worker_loop(job, Some((worker_ref, receiver))))
        .map_err(|error| error.to_string())?;
    slots.push(worker);
    Ok((command_tx, control_tx, terminate))
}

fn worker_loop(
    mut job: RuntimeJob,
    slot: Option<(Weak<WorkerSlot>, mpsc::Receiver<WorkerMessage>)>,
) {
    let mut isolate = None::<v8::OwnedIsolate>;
    // The global handle is destroyed before replacing or dropping its isolate.
    let mut next_context = None;
    let mut cells_since_collection = 0;
    loop {
        let catalog = Arc::clone(&job.request.enabled_tools);
        let events = job.events.clone();
        let termination = Arc::clone(&job.termination);
        let failure = job.task_failure_handler.clone();
        let result = supervise_runtime(&events, failure, || {
            if isolate.is_none() {
                isolate = Some(new_isolate()?);
            }
            let isolate = isolate.as_mut().unwrap();
            let context = match next_context.take() {
                Some((context, None)) => context,
                Some((context, Some(previous)))
                    if Weak::ptr_eq(&previous, &Arc::downgrade(&catalog)) =>
                {
                    context
                }
                _ => fresh_context(isolate, /*tools*/ None)?,
            };
            Ok(run_job(isolate, context, job))
        });
        let termination = {
            let mut state = termination.lock().unwrap();
            std::mem::replace(&mut *state, Termination::Finished)
        };
        let panicked = result.is_none();
        let (event, exited, external_bytes) = match result {
            Some(Ok(result)) => result,
            Some(Err(error_text)) => (
                Some(RuntimeEvent::Result {
                    stored_value_writes: HashMap::new(),
                    error_text: Some(error_text),
                }),
                false,
                0,
            ),
            None => (None, false, 0),
        };
        let mut collect = false;
        let mut recycle = false;
        let requested = matches!(termination, Termination::Requested);
        let interrupted = matches!(termination, Termination::Interrupted);

        let idle_limit = if recent_large_result() {
            1
        } else if option_env!("ASM_BUILD_VARIANT") == Some("x86-64-v3-pgo")
            && Arc::strong_count(&catalog) > 1
        {
            MAX_BURST_WORKERS
        } else {
            MAX_IDLE_WORKERS
        };
        if let Some(current) = isolate.as_mut() {
            let stats = current.get_heap_statistics();
            // V8 does not count external JSON strings in used_heap_size.
            let used = stats
                .used_heap_size()
                .saturating_add(stats.external_memory());
            recycle =
                panicked || interrupted || exited || used > RECYCLE_HEAP_BYTES || slot.is_none();
            cells_since_collection += 1;
            collect = stats.used_heap_size() >= COLLECT_HEAP_BYTES
                || external_bytes >= COLLECT_EXTERNAL_BYTES
                || stats.external_memory() >= COLLECT_EXTERNAL_BYTES
                || cells_since_collection >= COLLECT_INTERVAL_CELLS;
            if requested && !recycle && collect {
                // Release large parked buffers before acknowledging termination.
                current.low_memory_notification();
                cells_since_collection = 0;
                collect = false;
            }
        }
        if let Some((worker, _)) = &slot
            && let Some(worker) = worker.upgrade()
        {
            // Let the next sequential call queue on this worker before sending the
            // result; it need not start a disposable isolate during post-cell cleanup.
            worker.state.store(IDLE, Ordering::Release);
        }
        if let Some(event) = event.filter(|_| !requested) {
            let _ = events.blocking_send(event);
        }
        drop(events);
        if let Some(current) = isolate.as_mut() {
            if recycle {
                drop(current.remove_slot::<RuntimeState>());
                current.cancel_terminate_execution();
                isolate = None;
                cells_since_collection = 0;
            } else {
                if collect {
                    current.low_memory_notification();
                    cells_since_collection = 0;
                }
                if idle_limit > 1 {
                    // Pre-bind only a shared catalog. A replacement gets a fresh
                    // realm; a weak reference cannot keep stale definitions alive.
                    let tools = (idle_limit == MAX_BURST_WORKERS
                        && catalog.len() <= globals::MAX_CACHED_TOOLS)
                        .then_some(&catalog);
                    next_context = fresh_context(current, tools)
                        .ok()
                        .map(|context| (context, tools.map(Arc::downgrade)));
                }
            }
        }
        drop(catalog);
        let Some((worker, receiver)) = &slot else {
            return;
        };
        register_idle_worker(worker, idle_limit);
        let message = wait_until_claimed(worker, receiver, || {
            if let Some(isolate) = isolate.as_mut() {
                isolate.low_memory_notification();
                cells_since_collection = 0;
            }
        });
        IDLE_WORKERS
            .lock()
            .unwrap()
            .retain(|entry| !entry.ptr_eq(worker));
        match message {
            Some(WorkerMessage::Run(next)) => job = next,
            Some(WorkerMessage::Retire) | None => return,
        }
    }
}

fn register_idle_worker(worker: &Weak<WorkerSlot>, limit: usize) {
    let mut idle = IDLE_WORKERS.lock().unwrap();
    if !worker
        .upgrade()
        .is_some_and(|worker| worker.state.load(Ordering::Acquire) == IDLE)
    {
        return;
    }
    idle.retain(|entry| {
        entry
            .upgrade()
            .is_some_and(|worker| worker.state.load(Ordering::Acquire) == IDLE)
    });
    idle.push_back(worker.clone());
    while idle.len() > limit {
        if let Some(oldest) = idle.pop_front().and_then(|entry| entry.upgrade())
            && oldest
                .state
                .compare_exchange(IDLE, RETIRING, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
        {
            let _ = oldest.sender.send(WorkerMessage::Retire);
        }
    }
}

fn wait_until_claimed(
    worker: &Weak<WorkerSlot>,
    receiver: &mpsc::Receiver<WorkerMessage>,
    collect: impl FnOnce(),
) -> Option<WorkerMessage> {
    // After one round of calls, retain only the most recent idle workers.
    let deadline = Instant::now() + IDLE_RETIRE_DELAY;
    match receiver.recv_timeout(BURST_DELAY) {
        Ok(message) => return Some(message),
        Err(mpsc::RecvTimeoutError::Disconnected) => return None,
        Err(mpsc::RecvTimeoutError::Timeout) => {
            if !IDLE_WORKERS
                .lock()
                .unwrap()
                .iter()
                .rev()
                .take(MAX_IDLE_WORKERS)
                .any(|entry| entry.ptr_eq(worker))
                && worker
                    .upgrade()?
                    .state
                    .compare_exchange(IDLE, RETIRING, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
            {
                return None;
            }
        }
    }
    match receiver.recv_timeout(IDLE_GC_DELAY - BURST_DELAY) {
        Ok(message) => return Some(message),
        Err(mpsc::RecvTimeoutError::Disconnected) => return None,
        Err(mpsc::RecvTimeoutError::Timeout) => {
            if worker
                .upgrade()
                .is_some_and(|worker| worker.state.load(Ordering::Acquire) == IDLE)
            {
                collect();
            }
        }
    }
    match receiver.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        Ok(message) => Some(message),
        Err(mpsc::RecvTimeoutError::Disconnected) => None,
        Err(mpsc::RecvTimeoutError::Timeout) => {
            let worker = worker.upgrade()?;
            let claim =
                worker
                    .state
                    .compare_exchange(IDLE, RETIRING, Ordering::AcqRel, Ordering::Acquire);
            drop(worker);
            match claim {
                // A caller claimed the worker just before the deadline. The
                // claim is published before its message is sent.
                Err(BUSY) => receiver.recv().ok(),
                Ok(_) | Err(RETIRING) => None,
                Err(_) => unreachable!(),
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

fn fresh_context(
    isolate: &mut v8::OwnedIsolate,
    tools: Option<&ToolCatalog>,
) -> Result<v8::Global<v8::Context>, String> {
    v8::scope!(let scope, isolate);
    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);
    globals::install_globals(scope)?;
    if let Some(tools) = tools {
        let global = context.global(scope);
        let key = v8::String::new(scope, "tools")
            .ok_or_else(|| "failed to allocate tools key".to_string())?;
        let tools = globals::build_tools_object(scope, tools)?;
        if global.set(scope, key.into(), tools.into()) != Some(true) {
            return Err("failed to install tools".to_string());
        }
    }
    Ok(v8::Global::new(scope, context))
}

fn run_job(
    isolate: &mut v8::OwnedIsolate,
    context: v8::Global<v8::Context>,
    job: RuntimeJob,
) -> (Option<RuntimeEvent>, bool, usize) {
    let _tokio = job.tokio.enter();
    // Match V8's default checkpoints, including on a throwing callback.
    // V8 skips automatic checkpoints while execution is terminating.
    let queue = v8::MicrotaskQueue::new(isolate, v8::MicrotasksPolicy::Auto);
    {
        let mut termination = job.termination.lock().unwrap();
        if matches!(*termination, Termination::Requested) {
            return (None, false, 0);
        }
        *termination = Termination::InJs(isolate.thread_safe_handle());
    }
    v8::scope!(let scope, isolate);
    let context = v8::Local::new(scope, &context);
    let default_queue = context
        .get_microtask_queue()
        .expect("fresh context has a default queue");
    context.set_microtask_queue(&queue);
    let (result, state) = {
        let scope = &mut v8::ContextScope::new(scope, context);
        scope.set_slot(RuntimeState {
            event_tx: job.events.clone(),
            pending_tool_calls: HashMap::new(),
            pending_timeouts: HashMap::new(),
            stored_values: job.stored_values,
            stored_value_writes: HashMap::new(),
            enabled_tools: job.request.enabled_tools,
            next_tool_call_id: 1,
            next_timeout_id: 1,
            tool_call_id: job.request.tool_call_id,
            runtime_command_tx: job.command_tx,
            exit_requested: false,
            external_bytes: 0,
        });
        let result = catch_unwind(AssertUnwindSafe(|| {
            let _ = job.events.blocking_send(RuntimeEvent::Started);
            if !job.request.tool_preloads.is_empty()
                && let Err(error) = globals::run_tool_preloads(scope, job.request.tool_preloads)
            {
                return Some(Some(error));
            }
            run_runtime(
                scope,
                &job.request.source,
                &job.events,
                &job.commands,
                &job.controls,
                job.pending_mode,
                &job.termination,
            )
        }));
        let state = scope
            .remove_slot::<RuntimeState>()
            .expect("active runtime state");
        (result, state)
    };
    // No microtask from this cell may run in a subsequent realm. Detach the
    // custom queue before dropping its handle (including on Rust unwind).
    context.set_microtask_queue(default_queue);
    let result = result.unwrap_or_else(|panic| std::panic::resume_unwind(panic));
    let event = result.map(|error_text| RuntimeEvent::Result {
        stored_value_writes: state.stored_value_writes,
        error_text: error_text.filter(|_| !state.exit_requested),
    });
    (event, state.exit_requested, state.external_bytes)
}
