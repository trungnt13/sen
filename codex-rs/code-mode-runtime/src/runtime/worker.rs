mod cell;

use std::collections::HashSet;
use std::collections::VecDeque;
use std::panic::AssertUnwindSafe;
use std::panic::catch_unwind;
use std::sync::Arc;
use std::sync::LazyLock;
use std::sync::Mutex;
use std::sync::Weak;
use std::sync::atomic::AtomicU64;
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
use crate::TaskFailureHandler;
use crate::session_runtime::CreateCellRequest;
use crate::session_runtime::StoredValues;

const MAX_IDLE_WORKERS: usize = 4;
const IDLE_GC_DELAY: Duration = Duration::from_millis(/*millis*/ 300);
const IDLE_RETIRE_DELAY: Duration = Duration::from_secs(/*secs*/ 30);
const OVERFLOW_AFTER: Duration = Duration::from_millis(/*millis*/ 2);

static IDLE_WORKERS: Mutex<VecDeque<Weak<WorkerSlot>>> = Mutex::new(VecDeque::new());
static NEXT_CELL: AtomicU64 = AtomicU64::new(1);
static BOOT: LazyLock<Instant> = LazyLock::new(Instant::now);

/// A warm isolate belongs to exactly one session, even while its cells are parked.
#[derive(Default)]
pub(crate) struct RuntimeWorker(Mutex<Option<Arc<WorkerSlot>>>);

struct WorkerSlot {
    sender: mpsc::Sender<WorkerMessage>,
    gate: Mutex<WorkerGate>,
    execution: Mutex<ExecutionState>,
    js_started_ms: AtomicU64,
}

#[derive(Default)]
struct WorkerGate {
    pending_or_live: usize,
    retiring: bool,
}

impl WorkerGate {
    fn is_idle(&self) -> bool {
        self.pending_or_live == 0 && !self.retiring
    }
}

#[derive(Default)]
struct ExecutionState {
    isolate_handle: Option<v8::IsolateHandle>,
    running_cell: Option<u64>,
    terminated_cells: HashSet<u64>,
}

enum WorkerMessage {
    StartCell(Arc<CellLink>),
    CellCommand(u64),
    CellControl(u64, RuntimeControlCommand),
    TerminateCell(u64),
    Retire,
}

struct RuntimeJob {
    request: CreateCellRequest,
    stored_values: StoredValues,
    events: RuntimeEventSender,
    pending_mode: PendingRuntimeMode,
    task_failure_handler: Option<TaskFailureHandler>,
    tokio: tokio::runtime::Handle,
}

struct CellLink {
    key: u64,
    routing: Mutex<CellRouting>,
}

struct CellRouting {
    worker: Arc<WorkerSlot>,
    /// An admitted, not-yet-started job can transfer to an overflow worker.
    job: Option<RuntimeJob>,
    pending_commands: VecDeque<RuntimeCommand>,
    closed: bool,
}

pub(crate) struct TerminateHandle(Arc<CellLink>);

impl TerminateHandle {
    pub(crate) fn terminate_execution(&self) -> bool {
        self.0.terminate()
    }
}

impl Drop for TerminateHandle {
    fn drop(&mut self) {
        self.0.terminate();
    }
}

impl CellLink {
    fn terminate(&self) -> bool {
        let route = self.routing.lock().unwrap();
        if route.closed {
            return false;
        }
        let worker = &route.worker;
        let mut execution = worker.execution.lock().unwrap();
        if !execution.terminated_cells.insert(self.key) {
            return false;
        }
        if execution.running_cell == Some(self.key)
            && let Some(isolate) = &execution.isolate_handle
        {
            isolate.terminate_execution();
        }
        worker
            .sender
            .send(WorkerMessage::TerminateCell(self.key))
            .is_ok()
    }
}

#[derive(Clone)]
pub(crate) struct RuntimeCommandSender(CommandTarget);

#[derive(Clone)]
enum CommandTarget {
    Worker(Arc<CellLink>),
    #[cfg(test)]
    Test(mpsc::Sender<RuntimeCommand>),
}

pub(crate) struct RuntimeControlSender(ControlTarget);

enum ControlTarget {
    Worker(Arc<CellLink>),
    #[cfg(test)]
    Test(mpsc::Sender<RuntimeControlCommand>),
}

impl RuntimeCommandSender {
    pub(crate) fn send(&self, command: RuntimeCommand) -> Result<(), ()> {
        match &self.0 {
            CommandTarget::Worker(cell) => {
                if matches!(command, RuntimeCommand::Terminate) {
                    cell.terminate();
                    return Ok(());
                }
                let mut route = cell.routing.lock().unwrap();
                if route.closed {
                    return Err(());
                }
                let was_empty = route.pending_commands.is_empty();
                route.pending_commands.push_back(command);
                if was_empty && route.job.is_none() {
                    route
                        .worker
                        .sender
                        .send(WorkerMessage::CellCommand(cell.key))
                        .map_err(|_| ())?;
                }
                Ok(())
            }
            #[cfg(test)]
            CommandTarget::Test(sender) => sender.send(command).map_err(|_| ()),
        }
    }
}

impl RuntimeControlSender {
    pub(crate) fn send(&self, command: RuntimeControlCommand) -> Result<(), ()> {
        match &self.0 {
            ControlTarget::Worker(cell) => {
                if matches!(command, RuntimeControlCommand::Terminate) {
                    cell.terminate();
                    return Ok(());
                }
                let route = cell.routing.lock().unwrap();
                if route.closed {
                    return Err(());
                }
                route
                    .worker
                    .sender
                    .send(WorkerMessage::CellControl(cell.key, command))
                    .map_err(|_| ())
            }
            #[cfg(test)]
            ControlTarget::Test(sender) => sender.send(command).map_err(|_| ()),
        }
    }
}

#[cfg(test)]
impl From<mpsc::Sender<RuntimeCommand>> for RuntimeCommandSender {
    fn from(sender: mpsc::Sender<RuntimeCommand>) -> Self {
        Self(CommandTarget::Test(sender))
    }
}

#[cfg(test)]
impl From<mpsc::Sender<RuntimeControlCommand>> for RuntimeControlSender {
    fn from(sender: mpsc::Sender<RuntimeControlCommand>) -> Self {
        Self(ControlTarget::Test(sender))
    }
}

pub(crate) fn spawn_runtime(
    worker: &RuntimeWorker,
    stored_values: StoredValues,
    request: CreateCellRequest,
    events: impl Into<RuntimeEventSender>,
    pending_mode: PendingRuntimeMode,
    task_failure_handler: Option<TaskFailureHandler>,
) -> Result<(RuntimeCommandSender, RuntimeControlSender, TerminateHandle), String> {
    let mut slot = worker.0.lock().unwrap();
    let (destination, watch) = if let Some(worker) = slot.as_ref() {
        let mut gate = worker.gate.lock().unwrap();
        if !gate.retiring && !worker.sender_is_overdue() {
            let watch = gate.pending_or_live != 0;
            gate.pending_or_live += 1;
            (Arc::clone(worker), watch)
        } else {
            let disposable = !gate.retiring;
            drop(gate);
            let fresh = start_worker(disposable)?;
            if !disposable {
                *slot = Some(Arc::clone(&fresh));
            }
            (fresh, false)
        }
    } else {
        let fresh = start_worker(/*disposable*/ false)?;
        *slot = Some(Arc::clone(&fresh));
        (fresh, false)
    };
    let cell = Arc::new(CellLink {
        key: NEXT_CELL.fetch_add(1, Ordering::Relaxed),
        routing: Mutex::new(CellRouting {
            worker: Arc::clone(&destination),
            job: Some(RuntimeJob {
                request,
                stored_values,
                events: events.into(),
                pending_mode,
                task_failure_handler,
                tokio: tokio::runtime::Handle::current(),
            }),
            pending_commands: VecDeque::new(),
            closed: false,
        }),
    });
    if destination
        .sender
        .send(WorkerMessage::StartCell(Arc::clone(&cell)))
        .is_err()
    {
        {
            let mut gate = destination.gate.lock().unwrap();
            gate.pending_or_live -= 1;
            gate.retiring = true;
        }
        let disposable = !slot
            .as_ref()
            .is_some_and(|worker| Arc::ptr_eq(worker, &destination));
        let replacement = start_worker(disposable)?;
        cell.routing.lock().unwrap().worker = Arc::clone(&replacement);
        replacement
            .sender
            .send(WorkerMessage::StartCell(Arc::clone(&cell)))
            .map_err(|error| error.to_string())?;
        if !disposable {
            *slot = Some(replacement);
        }
    } else if watch {
        // A cell can queue in the first two milliseconds of a turn which later
        // turns out to be CPU-bound. Re-route only while its start is unclaimed.
        tokio::spawn(rescue_start(Arc::downgrade(&cell)));
    }
    Ok((
        RuntimeCommandSender(CommandTarget::Worker(Arc::clone(&cell))),
        RuntimeControlSender(ControlTarget::Worker(Arc::clone(&cell))),
        TerminateHandle(cell),
    ))
}

impl WorkerSlot {
    fn sender_is_overdue(&self) -> bool {
        let started_ms = self.js_started_ms.load(Ordering::Acquire);
        started_ms != 0
            && monotonic_ms().saturating_sub(started_ms) >= OVERFLOW_AFTER.as_millis() as u64
    }

    fn release_cell(&self) {
        self.gate.lock().unwrap().pending_or_live -= 1;
    }
}

fn monotonic_ms() -> u64 {
    // Zero denotes no active JavaScript turn.
    BOOT.elapsed().as_millis() as u64 + 1
}

async fn rescue_start(cell: Weak<CellLink>) {
    loop {
        tokio::time::sleep(OVERFLOW_AFTER).await;
        let Some(cell) = cell.upgrade() else { return };
        let mut route = cell.routing.lock().unwrap();
        if route.job.is_none() || route.closed {
            return;
        }
        if !route.worker.sender_is_overdue() {
            continue;
        }
        if route
            .worker
            .execution
            .lock()
            .unwrap()
            .terminated_cells
            .contains(&cell.key)
        {
            return;
        }
        let Ok(worker) = start_worker(/*disposable*/ true) else {
            return;
        };
        if worker
            .sender
            .send(WorkerMessage::StartCell(Arc::clone(&cell)))
            .is_ok()
        {
            // The new worker cannot claim the job until this routing lock is released.
            route.worker.release_cell();
            route.worker = worker;
        }
        return;
    }
}

fn start_worker(disposable: bool) -> Result<Arc<WorkerSlot>, String> {
    let (sender, receiver) = mpsc::channel();
    let worker = Arc::new(WorkerSlot {
        sender,
        gate: Mutex::new(WorkerGate {
            pending_or_live: 1,
            retiring: false,
        }),
        execution: Mutex::new(ExecutionState::default()),
        js_started_ms: AtomicU64::new(0),
    });
    let worker_ref = Arc::downgrade(&worker);
    thread::Builder::new()
        .spawn(move || worker_loop(worker_ref, receiver, disposable))
        .map_err(|error| error.to_string())?;
    Ok(worker)
}

fn worker_loop(
    worker: Weak<WorkerSlot>,
    receiver: mpsc::Receiver<WorkerMessage>,
    disposable: bool,
) {
    let mut engine = cell::Engine::default();
    while let Some(message) = if !disposable
        && worker
            .upgrade()
            .is_some_and(|worker| worker.gate.lock().unwrap().is_idle())
    {
        register_idle_worker(&mut IDLE_WORKERS.lock().unwrap(), &worker);
        let message =
            wait_until_claimed(&worker, &receiver, IDLE_RETIRE_DELAY, || engine.collect());
        IDLE_WORKERS
            .lock()
            .unwrap()
            .retain(|entry| !entry.ptr_eq(&worker));
        message
    } else {
        receiver.recv().ok()
    } {
        let Some(worker) = worker.upgrade() else {
            break;
        };
        match message {
            WorkerMessage::StartCell(link) => {
                let job = {
                    let mut route = link.routing.lock().unwrap();
                    if !Arc::ptr_eq(&route.worker, &worker) {
                        continue; // Rescued by an overflow worker before it started.
                    }
                    route.job.take().expect("unclaimed cell start")
                };
                engine.start(&worker, link, job);
            }
            WorkerMessage::CellCommand(key) => engine.drain(&worker, key),
            WorkerMessage::CellControl(key, control) => engine.control(&worker, key, control),
            WorkerMessage::TerminateCell(key) => engine.terminate(&worker, key),
            WorkerMessage::Retire => break,
        }
        if disposable && worker.gate.lock().unwrap().pending_or_live == 0 {
            return;
        }
        engine.prepare_next();
    }
}

fn register_idle_worker(idle: &mut VecDeque<Weak<WorkerSlot>>, worker: &Weak<WorkerSlot>) {
    if !worker
        .upgrade()
        .is_some_and(|worker| worker.gate.lock().unwrap().is_idle())
    {
        return;
    }
    idle.retain(|entry| {
        entry
            .upgrade()
            .is_some_and(|worker| worker.gate.lock().unwrap().is_idle())
    });
    idle.push_back(worker.clone());
    while idle.len() > MAX_IDLE_WORKERS {
        if let Some(oldest) = idle.pop_front().and_then(|entry| entry.upgrade()) {
            let mut gate = oldest.gate.lock().unwrap();
            if gate.is_idle() {
                gate.retiring = true;
                let _ = oldest.sender.send(WorkerMessage::Retire);
            }
        }
    }
}

fn wait_until_claimed(
    worker: &Weak<WorkerSlot>,
    receiver: &mpsc::Receiver<WorkerMessage>,
    retire_after: Duration,
    collect: impl FnOnce(),
) -> Option<WorkerMessage> {
    let deadline = Instant::now() + retire_after;
    match receiver.recv_timeout(IDLE_GC_DELAY.min(retire_after)) {
        Ok(message) => return Some(message),
        Err(mpsc::RecvTimeoutError::Disconnected) => return None,
        Err(mpsc::RecvTimeoutError::Timeout) => {
            if retire_after > IDLE_GC_DELAY
                && worker
                    .upgrade()
                    .is_some_and(|worker| worker.gate.lock().unwrap().is_idle())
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
            let mut gate = worker.gate.lock().unwrap();
            if gate.pending_or_live == 0 {
                gate.retiring = true;
                return None;
            }
            drop(gate);
            drop(worker);
            // Admission incremented the gate before sending StartCell.
            receiver.recv().ok()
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

#[cfg(test)]
#[path = "worker_tests.rs"]
mod tests;
