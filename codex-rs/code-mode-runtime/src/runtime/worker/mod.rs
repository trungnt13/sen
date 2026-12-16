mod cell;
mod pool;
mod route;

use std::collections::HashMap;
use std::collections::VecDeque;
use std::panic::AssertUnwindSafe;
use std::panic::catch_unwind;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::time::Duration;
use std::time::Instant;

use super::PendingRuntimeMode;
use super::RuntimeCommand;
use super::RuntimeControlCommand;
use super::RuntimeEvent;
use super::RuntimeEventSender;
use super::globals;
use crate::TaskFailureHandler;
use crate::session_runtime::CreateCellRequest;
use crate::session_runtime::StoredValues;
use cell::Cell;
use cell::Outcome;
use cell::Turn;
use route::CellRoute;
pub(crate) use route::RuntimeCommandSender;
pub(crate) use route::RuntimeControlSender;
pub(crate) use route::TerminateHandle;
use route::Termination;

const SINGLE_WORKER_COLLECT_HEAP_BYTES: usize = 2560 * 1024;
const MULTI_WORKER_COLLECT_HEAP_BYTES: usize = 2 * 1024 * 1024;
const COLLECT_EXTERNAL_BYTES: usize = 512 * 1024;
const COLLECT_INTERVAL_CELLS: usize = 32;
const PARKED_CELL_HEAP_ALLOWANCE: usize = 256 * 1024;
const URGENT_COLLECT_HEAP_BYTES: usize = 6 * 1024 * 1024;
const URGENT_COLLECT_EXTERNAL_BYTES: usize = 1024 * 1024;
const IMMEDIATE_COLLECT_HEAP_BYTES: usize = 10 * 1024 * 1024;
const IMMEDIATE_COLLECT_EXTERNAL_BYTES: usize = 2 * 1024 * 1024;
const LARGE_TOOL_RESPONSE_BYTES: usize = 256 * 1024;
const RECYCLE_HEAP_BYTES: usize = 24 * 1024 * 1024;

const HEAVY_TURN_DURATION: Duration = Duration::from_millis(/*millis*/ 10);

/// Dispatches a session's cells to the host's shared pool.
#[derive(Default)]
pub(crate) struct RuntimeWorker {
    prefer_clean_worker: Arc<AtomicBool>,
}

enum WorkerMessage {
    Run(u64, RuntimeJob),
    Cell(u64, CellInput),
}

enum CellInput {
    Command(RuntimeCommand),
    Control(RuntimeControlCommand),
}

struct RuntimeJob {
    request: CreateCellRequest,
    prefer_clean_worker: Arc<AtomicBool>,
    stored_values: StoredValues,
    events: RuntimeEventSender,
    command_tx: RuntimeCommandSender,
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
) -> Result<(RuntimeCommandSender, RuntimeControlSender, TerminateHandle), String> {
    let route = Arc::new(CellRoute::new());
    let (command_tx, controls, terminate) = route.handles();
    let job = RuntimeJob {
        request,
        prefer_clean_worker: Arc::clone(&worker.prefer_clean_worker),
        stored_values,
        events: events.into(),
        command_tx: command_tx.clone(),
        pending_mode,
        termination: Arc::clone(&terminate.state),
        task_failure_handler,
        tokio: tokio::runtime::Handle::current(),
    };
    pool::dispatch(route, job)?;
    Ok((command_tx, controls, terminate))
}

struct Mailbox {
    receiver: mpsc::Receiver<WorkerMessage>,
    deferred: VecDeque<WorkerMessage>,
}

impl Mailbox {
    fn try_next(&mut self) -> Option<WorkerMessage> {
        self.deferred
            .pop_front()
            .or_else(|| self.receiver.try_recv().ok())
    }

    fn try_next_small(&mut self) -> Option<WorkerMessage> {
        let message = self.try_next()?;
        if let WorkerMessage::Cell(
            _,
            CellInput::Command(RuntimeCommand::ToolResponse { result, .. }),
        ) = &message
            && result
                .encoded_len()
                .is_some_and(|len| len >= LARGE_TOOL_RESPONSE_BYTES)
        {
            // Collect the previous turn's garbage before parsing another large response.
            self.deferred.push_front(message);
            return None;
        }
        Some(message)
    }

    fn ready_command(&mut self, id: u64) -> Option<RuntimeCommand> {
        // Observe the frontier only after any commands already sent while JS
        // was running. Keep unrelated cells' messages in their original order.
        if let Some(index) = self.deferred.iter().position(|message| {
            matches!(message, WorkerMessage::Cell(cell_id, CellInput::Command(_)) if *cell_id == id)
        }) {
            if let Some(WorkerMessage::Cell(_, CellInput::Command(command))) = self.deferred.remove(index) {
                return Some(command);
            }
            unreachable!("selected message is a command for this cell");
        }
        while let Ok(message) = self.receiver.try_recv() {
            match message {
                WorkerMessage::Cell(cell_id, CellInput::Command(command)) if cell_id == id => {
                    return Some(command);
                }
                other => self.deferred.push_back(other),
            }
        }
        None
    }
}

struct Engine {
    // Global handles and queues must be destroyed before their isolate.
    next_context: Option<v8::Global<v8::Context>>,
    cached_helpers: Option<v8::Global<v8::UnboundScript>>,
    isolate: v8::OwnedIsolate,
}

impl Engine {
    fn collect(&mut self, parked_count: usize) -> (usize, usize) {
        self.isolate.low_memory_notification();
        if parked_count == 0 {
            (0, 0)
        } else {
            let stats = self.isolate.get_heap_statistics();
            (stats.used_heap_size(), stats.external_memory())
        }
    }
}

fn worker_loop(
    id: Option<u64>,
    receiver: mpsc::Receiver<WorkerMessage>,
    mut message: WorkerMessage,
) {
    let mut mailbox = Mailbox {
        receiver,
        deferred: VecDeque::new(),
    };
    let mut engine: Option<Engine> = None;
    let mut parked = HashMap::<u64, Cell>::new();
    let mut cells_since_collection = 0;
    let mut baseline_heap = 0;
    let mut baseline_external = 0;
    let mut pending_collect = false;
    let mut urgent_collect = false;
    loop {
        let (cell_id, cell, turn) = match message {
            WorkerMessage::Run(cell_id, job) => (cell_id, Some(Cell::new(job)), Some(Turn::Start)),
            WorkerMessage::Cell(cell_id, input) => {
                let mut cell = parked.remove(&cell_id);
                let turn = cell.as_mut().and_then(|cell| cell.accept(input));
                (cell_id, cell, turn)
            }
        };
        let mut event = None;
        let mut completed_cleanly = false;
        let mut collect_now = false;
        let mut cancelled = false;
        if let Some(mut cell) = cell {
            if let Some(mut turn) = turn {
                let mut started = None;
                let outcome = supervise_runtime(
                    &cell.events.clone(),
                    cell.task_failure_handler.clone(),
                    || {
                        if engine.is_none() {
                            if let Err(error_text) = crate::v8_init::ensure_v8_initialized() {
                                return cell.finish_initialization_failure(error_text);
                            }
                            let mut isolate = v8::Isolate::new(Default::default());
                            isolate.set_host_import_module_dynamically_callback(
                                super::module_loader::dynamic_import_callback,
                            );
                            engine = Some(Engine {
                                next_context: None,
                                cached_helpers: None,
                                isolate,
                            });
                        }
                        let engine = engine.as_mut().unwrap();
                        loop {
                            if matches!(turn, Turn::ResumeEmpty) {
                                return Outcome::Pending;
                            }
                            if matches!(turn, Turn::Start) {
                                started = Some(Instant::now());
                            }
                            let outcome = cell.step(engine, turn);
                            if !matches!(outcome, Outcome::Pending) {
                                return outcome;
                            }
                            let Some(command) = cell
                                .queued_commands
                                .pop_front()
                                .or_else(|| mailbox.ready_command(cell_id))
                            else {
                                return Outcome::Pending;
                            };
                            turn = Turn::Command(command);
                        }
                    },
                );
                let Some(outcome) = outcome else {
                    for (_, cell) in parked.drain() {
                        *cell.termination.lock().unwrap() = Termination::Finished;
                        report_runtime_panic(&cell.events, cell.task_failure_handler.as_ref());
                    }
                    break;
                };
                let external_bytes = cell.take_external_bytes();
                let mut recycle = false;
                cancelled = matches!(outcome, Outcome::Cancelled);
                let pending = matches!(outcome, Outcome::Pending);
                match outcome {
                    Outcome::Pending => {
                        cell.mark_pending();
                        event = Some((cell.events.clone(), Some(RuntimeEvent::Pending)));
                        parked.insert(cell_id, cell);
                    }
                    Outcome::Completed {
                        event: result,
                        recycle: should_recycle,
                    } => {
                        recycle = should_recycle;
                        completed_cleanly = !should_recycle;
                        let heavy = completed_cleanly
                            && !cell.ever_parked
                            && started.is_some_and(|start| start.elapsed() >= HEAVY_TURN_DURATION);
                        cell.prefer_clean_worker.store(heavy, Ordering::Relaxed);
                        if heavy && let Some(id) = id {
                            pool::mark_heavy(id);
                        }
                        cells_since_collection += 1;
                        event = Some((cell.into_events(), Some(result)));
                    }
                    Outcome::Cancelled => {
                        *cell.termination.lock().unwrap() = Termination::Finished;
                        // Hold the final sender until after collecting this cell's buffers.
                        event = Some((cell.into_events(), None));
                    }
                }
                if !pending && let Some(current) = &mut engine {
                    let stats = current.isolate.get_heap_statistics();
                    let heap_bytes = stats.used_heap_size();
                    let external_memory = stats.external_memory();
                    let used = heap_bytes.saturating_add(external_memory);
                    // Ignore the live heap retained by the last collection.
                    if parked.is_empty() {
                        baseline_heap = 0;
                        baseline_external = 0;
                    }
                    let heap_growth = heap_bytes.saturating_sub(baseline_heap);
                    let external_growth = external_memory.saturating_sub(baseline_external);
                    // Allow for live parked contexts so they don't force a full GC every turn.
                    let base_collect_heap = if pool::worker_count() <= 1 {
                        SINGLE_WORKER_COLLECT_HEAP_BYTES
                    } else {
                        MULTI_WORKER_COLLECT_HEAP_BYTES
                    };
                    let collect_heap_bytes = base_collect_heap
                        .saturating_add(parked.len().saturating_mul(PARKED_CELL_HEAP_ALLOWANCE));
                    let large = heap_growth >= collect_heap_bytes
                        || external_bytes >= COLLECT_EXTERNAL_BYTES
                        || external_growth >= COLLECT_EXTERNAL_BYTES;
                    if parked.is_empty() && (id.is_none() || recycle || used > RECYCLE_HEAP_BYTES) {
                        engine = None;
                        baseline_heap = 0;
                        baseline_external = 0;
                        if large {
                            pool::trim_process_heap();
                        }
                        cells_since_collection = 0;
                        pending_collect = false;
                        urgent_collect = false;
                    } else {
                        pending_collect |=
                            large || cells_since_collection >= COLLECT_INTERVAL_CELLS;
                        urgent_collect |= heap_growth >= URGENT_COLLECT_HEAP_BYTES
                            || external_bytes >= URGENT_COLLECT_EXTERNAL_BYTES
                            || external_growth >= URGENT_COLLECT_EXTERNAL_BYTES;
                        collect_now = (large && (cancelled || recycle))
                            || heap_growth >= IMMEDIATE_COLLECT_HEAP_BYTES
                            || external_growth >= IMMEDIATE_COLLECT_EXTERNAL_BYTES;
                    }
                }
            } else {
                parked.insert(cell_id, cell);
            }
        }

        // While this worker is marked running, only its own cells can send
        // new messages to its mailbox. Drain them before collecting, but
        // collect before accepting a job from the shared queue or going idle.
        let ready = if pending_collect && !collect_now && !parked.is_empty() {
            mailbox.try_next_small()
        } else {
            None
        };
        let collect = pending_collect && ready.is_none();
        let collect_after_event = collect && !cancelled;
        if collect_after_event {
            if let Some(id) = id {
                let kind = if urgent_collect {
                    pool::CollectKind::Urgent
                } else {
                    pool::CollectKind::Routine
                };
                pool::begin_collect(id, parked.len(), kind);
            }
            send_runtime_event(event.take());
        }
        if collect {
            (baseline_heap, baseline_external) = engine.as_mut().unwrap().collect(parked.len());
            if urgent_collect && !parked.is_empty() {
                pool::trim_process_heap();
            }
            cells_since_collection = 0;
            pending_collect = false;
            urgent_collect = false;
        }
        let next = ready.or_else(|| match id {
            Some(id) if collect_after_event => pool::finish_collect(id, parked.len(), &mut mailbox),
            Some(id) => pool::next_or_publish_idle(id, parked.len(), &mut mailbox),
            None => mailbox.try_next(),
        });
        send_runtime_event(event);
        if let Some(next) = next {
            message = next;
            continue;
        }
        if completed_cleanly
            && parked.is_empty()
            && id.is_some()
            && let Some(engine) = &mut engine
            && pool::can_prewarm(&mut mailbox)
        {
            // Publish idle and the result first. A new job can claim this worker
            // while its next realm is being prepared.
            engine.next_context =
                globals::fresh_context(&mut engine.isolate, &mut engine.cached_helpers).ok();
        }
        let next = match id {
            Some(id) => pool::wait_for_work(id, parked.len(), &mut mailbox, || {
                if let Some(engine) = &mut engine {
                    engine.next_context = None;
                    (baseline_heap, baseline_external) = engine.collect(parked.len());
                }
                cells_since_collection = 0;
                urgent_collect = false;
                pool::trim_process_heap();
            }),
            None if parked.is_empty() => None,
            None => mailbox.receiver.recv().ok(),
        };
        let Some(next) = next else {
            break;
        };
        message = next;
    }
    drop(parked);
    drop(engine);
    pool::trim_process_heap();
}

fn send_runtime_event(event: Option<(RuntimeEventSender, Option<RuntimeEvent>)>) {
    if let Some((events, Some(event))) = event {
        let _ = events.blocking_send(event);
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
            report_runtime_panic(events, task_failure_handler.as_ref());
            None
        }
    }
}

fn report_runtime_panic(
    events: &RuntimeEventSender,
    task_failure_handler: Option<&TaskFailureHandler>,
) {
    if let Some(handler) = task_failure_handler {
        handler("code-mode V8 runtime thread panicked".to_string());
    }
    let _ = events.blocking_send(RuntimeEvent::ThreadPanicked);
}
