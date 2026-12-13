use std::collections::HashMap;
use std::panic::AssertUnwindSafe;
use std::panic::catch_unwind;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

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
use crate::v8_init::ensure_v8_initialized;

const IDLE_GC_DELAY: Duration = Duration::from_millis(/*millis*/ 300);
const COLLECT_HEAP_BYTES: usize = 3 * 1024 * 1024;
const COLLECT_EXTERNAL_BYTES: usize = 1024 * 1024;
const COLLECT_INTERVAL_CELLS: usize = 16;
const RECYCLE_HEAP_BYTES: usize = 24 * 1024 * 1024;

/// The session's private V8 worker; only concurrent cells get disposable workers.
#[derive(Default)]
pub(crate) struct RuntimeWorker(Mutex<Option<WorkerSlot>>);

struct WorkerSlot {
    sender: mpsc::Sender<RuntimeJob>,
    busy: Arc<AtomicBool>,
}

/// An isolate may serve another cell by the time the actor cleans up. Do not
/// let the actor retain the isolate's raw, indefinitely valid termination handle.
#[derive(Clone, Default)]
pub(crate) struct TerminateHandle(Arc<Mutex<Termination>>);

#[derive(Default)]
enum Termination {
    #[default]
    Starting,
    Running(v8::IsolateHandle),
    Requested,
    Finished,
}

impl TerminateHandle {
    pub(crate) fn terminate_execution(&self) -> bool {
        let mut state = self.0.lock().unwrap();
        match &*state {
            Termination::Running(isolate) => {
                let requested = isolate.terminate_execution();
                *state = Termination::Requested;
                requested
            }
            Termination::Starting => {
                *state = Termination::Requested;
                true
            }
            Termination::Requested | Termination::Finished => false,
        }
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
    terminate: TerminateHandle,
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
    let terminate = TerminateHandle::default();
    let mut job = RuntimeJob {
        request,
        stored_values,
        events: events.into(),
        commands,
        controls,
        command_tx: command_tx.clone(),
        pending_mode,
        terminate: terminate.clone(),
        task_failure_handler,
        tokio: tokio::runtime::Handle::current(),
    };
    let mut slot = worker.0.lock().unwrap();
    if let Some(worker) = slot.as_ref() {
        if worker.busy.swap(true, Ordering::AcqRel) {
            drop(slot);
            thread::Builder::new()
                .spawn(move || worker_loop(job, None))
                .map_err(|error| error.to_string())?;
            return Ok((command_tx, control_tx, terminate));
        }
        // Channel capacity never blocks the Tokio reactor while V8 initializes.
        match worker.sender.send(job) {
            Ok(()) => return Ok((command_tx, control_tx, terminate)),
            Err(mpsc::SendError(returned)) => job = returned,
        }
    }
    let (sender, receiver) = mpsc::channel();
    let busy = Arc::new(AtomicBool::new(true));
    let worker_busy = Arc::clone(&busy);
    thread::Builder::new()
        .spawn(move || worker_loop(job, Some((worker_busy, receiver))))
        .map_err(|error| error.to_string())?;
    *slot = Some(WorkerSlot { sender, busy });
    Ok((command_tx, control_tx, terminate))
}

fn worker_loop(mut job: RuntimeJob, slot: Option<(Arc<AtomicBool>, mpsc::Receiver<RuntimeJob>)>) {
    let mut isolate = None::<v8::OwnedIsolate>;
    // The global handle is destroyed before replacing or dropping its isolate.
    let mut next_context = None;
    let mut cells_since_collection = 0;
    loop {
        let events = job.events.clone();
        let terminate = job.terminate.clone();
        let failure = job.task_failure_handler.clone();
        let result = supervise_runtime(&events, failure, || {
            if isolate.is_none() {
                isolate = Some(new_isolate()?);
            }
            let isolate = isolate.as_mut().unwrap();
            let context = match next_context.take() {
                Some(context) => context,
                None => fresh_context(isolate)?,
            };
            Ok(run_job(isolate, context, job))
        });
        let terminated = {
            let mut state = terminate.0.lock().unwrap();
            matches!(
                std::mem::replace(&mut *state, Termination::Finished),
                Termination::Requested
            )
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
        if let Some(current) = isolate.as_mut() {
            let stats = current.get_heap_statistics();
            // V8 does not count external JSON strings in used_heap_size.
            let used = stats
                .used_heap_size()
                .saturating_add(stats.external_memory());
            recycle =
                panicked || terminated || exited || used > RECYCLE_HEAP_BYTES || slot.is_none();
            cells_since_collection += 1;
            collect = stats.used_heap_size() >= COLLECT_HEAP_BYTES
                || external_bytes >= COLLECT_EXTERNAL_BYTES
                || stats.external_memory() >= COLLECT_EXTERNAL_BYTES
                || cells_since_collection >= COLLECT_INTERVAL_CELLS;
        }
        if let Some((busy, _)) = &slot {
            busy.store(false, Ordering::Release);
        }
        if let Some(event) = event {
            let _ = events.blocking_send(event);
        }
        drop(events);
        if let Some(current) = isolate.as_mut() {
            // The context and its handles have been dropped by run_job.
            #[cfg(target_os = "linux")]
            notify_context_disposed(current);
            if recycle {
                drop(current.remove_slot::<RuntimeState>());
                current.cancel_terminate_execution();
                current.low_memory_notification();
                isolate = None;
                cells_since_collection = 0;
            } else {
                if collect {
                    current.low_memory_notification();
                    cells_since_collection = 0;
                }
                next_context = fresh_context(current).ok();
            }
        }
        let Some((_, receiver)) = &slot else { return };
        job = match receiver.recv_timeout(IDLE_GC_DELAY) {
            Ok(job) => job,
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if let Some(isolate) = isolate.as_mut() {
                    isolate.low_memory_notification();
                    cells_since_collection = 0;
                }
                match receiver.recv() {
                    Ok(job) => job,
                    Err(_) => return,
                }
            }
        };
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

#[cfg(target_os = "linux")]
fn notify_context_disposed(isolate: &mut v8::Isolate) {
    // The pinned rusty_v8 does not wrap this API. Use the directly exported
    // Itanium C++ ABI symbol on Linux; explicit GC still runs on other platforms.
    unsafe extern "C" {
        #[link_name = "_ZN2v87Isolate27ContextDisposedNotificationEb"]
        fn context_disposed_notification(
            isolate: v8::UnsafeRawIsolatePtr,
            dependant_context: bool,
        ) -> i32;
    }
    // SAFETY: this is the live, entered isolate on its owning thread. No other
    // realm references this independent context, whose handles were just dropped.
    unsafe {
        context_disposed_notification(
            isolate.as_raw_isolate_ptr(),
            /*dependant_context*/ false,
        )
    };
}

fn new_isolate() -> Result<v8::OwnedIsolate, String> {
    ensure_v8_initialized()?;
    let mut isolate = v8::Isolate::new(v8::CreateParams::default());
    isolate.set_microtasks_policy(v8::MicrotasksPolicy::Explicit);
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

fn run_job(
    isolate: &mut v8::OwnedIsolate,
    context: v8::Global<v8::Context>,
    job: RuntimeJob,
) -> (Option<RuntimeEvent>, bool, usize) {
    let _tokio = job.tokio.enter();
    let queue = v8::MicrotaskQueue::new(isolate, v8::MicrotasksPolicy::Explicit);
    {
        let mut termination = job.terminate.0.lock().unwrap();
        if matches!(*termination, Termination::Requested) {
            return (None, false, 0);
        }
        *termination = Termination::Running(isolate.thread_safe_handle());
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
            if !job.request.tool_preloads.is_empty()
                && let Err(error) =
                    globals::run_tool_preloads(scope, &queue, job.request.tool_preloads)
            {
                return Some(Some(error));
            }
            run_runtime(
                scope,
                &queue,
                &job.request.source,
                &job.events,
                &job.commands,
                &job.controls,
                job.pending_mode,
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
