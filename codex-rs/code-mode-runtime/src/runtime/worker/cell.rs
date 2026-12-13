use std::collections::HashMap;
use std::panic::AssertUnwindSafe;
use std::panic::catch_unwind;
use std::panic::resume_unwind;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use super::CellLink;
use super::CommandTarget;
use super::RuntimeCommandSender;
use super::RuntimeJob;
use super::WorkerSlot;
use super::monotonic_ms;
use super::supervise_runtime;
use crate::TaskFailureHandler;
use crate::runtime::CompletionState;
use crate::runtime::PendingRuntimeMode;
use crate::runtime::RuntimeCommand;
use crate::runtime::RuntimeControlCommand;
use crate::runtime::RuntimeEvent;
use crate::runtime::RuntimeEventSender;
use crate::runtime::RuntimeState;
use crate::runtime::globals;
use crate::runtime::module_loader;
use crate::runtime::timers;
use crate::v8_init::ensure_v8_initialized;

const COLLECT_HEAP_BYTES: usize = 2 * 1024 * 1024;
const COLLECT_EXTERNAL_BYTES: usize = 512 * 1024;
const COLLECT_INTERVAL_CELLS: usize = 16;
const RECYCLE_HEAP_BYTES: usize = 24 * 1024 * 1024;

#[derive(Default)]
pub(super) struct Engine {
    // Drop every isolate-owned object before the isolate, including on unwind.
    active_cells: HashMap<u64, ActiveCell>,
    next_context: Option<v8::Global<v8::Context>>,
    isolate: Option<v8::OwnedIsolate>,
    cells_since_collection: usize,
    recycle_when_empty: bool,
}

struct ActiveCell {
    link: Arc<CellLink>,
    context: v8::Global<v8::Context>,
    queue: v8::MicrotaskQueueHandle,
    pending_promise: Option<v8::Global<v8::Promise>>,
    state: Option<RuntimeState>,
    events: RuntimeEventSender,
    pending_mode: PendingRuntimeMode,
    failure: Option<TaskFailureHandler>,
    tokio: tokio::runtime::Handle,
    paused: bool,
}

enum Turn<'a> {
    Start(&'a str, &'static [crate::ToolPreload]),
    Command(RuntimeCommand),
}

impl Engine {
    pub(super) fn start(&mut self, worker: &WorkerSlot, link: Arc<CellLink>, job: RuntimeJob) {
        let RuntimeJob {
            request,
            stored_values,
            events,
            pending_mode,
            task_failure_handler,
            tokio,
        } = job;
        let key = link.key;
        let created = supervise_runtime(&events, task_failure_handler.clone(), || {
            if worker
                .execution
                .lock()
                .unwrap()
                .terminated_cells
                .contains(&key)
            {
                return Ok(None);
            }
            if self.isolate.is_none() {
                ensure_v8_initialized()?;
                let mut isolate = v8::Isolate::new(v8::CreateParams::default());
                isolate.set_host_import_module_dynamically_callback(
                    module_loader::dynamic_import_callback,
                );
                worker.execution.lock().unwrap().isolate_handle =
                    Some(isolate.thread_safe_handle());
                self.isolate = Some(isolate);
            }
            let isolate = self.isolate.as_mut().unwrap();
            let context = match self.next_context.take() {
                Some(context) => context,
                None => fresh_context(isolate)?,
            };
            // Attach the cell's independent queue only during its own turns.
            let queue = v8::MicrotaskQueue::new(isolate, v8::MicrotasksPolicy::Auto);
            Ok::<_, String>(Some(ActiveCell {
                link: Arc::clone(&link),
                context,
                queue,
                pending_promise: None,
                state: Some(RuntimeState {
                    event_tx: events.clone(),
                    pending_tool_calls: HashMap::new(),
                    pending_timeouts: HashMap::new(),
                    stored_values,
                    stored_value_writes: HashMap::new(),
                    enabled_tools: request.enabled_tools,
                    next_tool_call_id: 1,
                    next_timeout_id: 1,
                    tool_call_id: request.tool_call_id,
                    runtime_command_tx: RuntimeCommandSender(CommandTarget::Worker(Arc::clone(
                        &link,
                    ))),
                    exit_requested: false,
                    external_bytes: 0,
                }),
                events: events.clone(),
                pending_mode,
                failure: task_failure_handler,
                tokio,
                paused: false,
            }))
        });
        match created {
            Some(Ok(Some(cell))) => {
                drop(events);
                let _ = cell.events.blocking_send(RuntimeEvent::Started);
                self.run(
                    worker,
                    cell,
                    Turn::Start(&request.source, request.tool_preloads),
                );
                self.drain(worker, key);
            }
            Some(Err(error_text)) => {
                if !close(worker, &link) {
                    let _ = events.blocking_send(RuntimeEvent::Result {
                        stored_value_writes: HashMap::new(),
                        error_text: Some(error_text),
                    });
                }
            }
            Some(Ok(None)) | None => {
                close(worker, &link);
            }
        }
    }

    pub(super) fn control(
        &mut self,
        worker: &WorkerSlot,
        key: u64,
        control: RuntimeControlCommand,
    ) {
        let Some(cell) = self.active_cells.get_mut(&key) else {
            return;
        };
        match control {
            RuntimeControlCommand::Continue | RuntimeControlCommand::Resume => {
                cell.paused = false;
                if matches!(control, RuntimeControlCommand::Resume)
                    && cell
                        .link
                        .routing
                        .lock()
                        .unwrap()
                        .pending_commands
                        .is_empty()
                {
                    cell.send_pending();
                } else {
                    self.drain(worker, key);
                }
            }
            RuntimeControlCommand::Terminate => self.terminate(worker, key),
        }
    }

    pub(super) fn drain(&mut self, worker: &WorkerSlot, key: u64) {
        while let Some(cell) = self.active_cells.get(&key) {
            if cell.paused {
                return;
            }
            let command = cell
                .link
                .routing
                .lock()
                .unwrap()
                .pending_commands
                .pop_front();
            let Some(command) = command else { return };
            let cell = self.active_cells.remove(&key).unwrap();
            self.run(worker, cell, Turn::Command(command));
        }
    }

    pub(super) fn terminate(&mut self, worker: &WorkerSlot, key: u64) {
        if let Some(cell) = self.active_cells.remove(&key) {
            self.finish(worker, cell, /*completion*/ None);
        }
    }

    fn run(&mut self, worker: &WorkerSlot, mut cell: ActiveCell, turn: Turn<'_>) {
        let key = cell.link.key;
        let isolate = self.isolate.as_mut().expect("active cell has an isolate");
        {
            let mut execution = worker.execution.lock().unwrap();
            if execution.terminated_cells.contains(&key) {
                drop(execution);
                self.finish(worker, cell, /*completion*/ None);
                return;
            }
            execution.running_cell = Some(key);
            worker
                .js_started_ms
                .store(monotonic_ms(), Ordering::Release);
        }
        let events = cell.events.clone();
        let result = supervise_runtime(&events, cell.failure.clone(), || {
            cell.run_turn(isolate, turn)
        });
        drop(events);
        let killed = {
            let mut execution = worker.execution.lock().unwrap();
            execution.running_cell = None;
            worker.js_started_ms.store(0, Ordering::Release);
            let killed = execution.terminated_cells.contains(&key);
            if killed
                || cell
                    .state
                    .as_ref()
                    .is_some_and(|state| state.exit_requested)
                || result.is_none()
            {
                isolate.cancel_terminate_execution();
            }
            killed
        };
        match result {
            Some(CompletionState::Pending) if !killed => {
                let has_commands = !cell
                    .link
                    .routing
                    .lock()
                    .unwrap()
                    .pending_commands
                    .is_empty();
                if !has_commands {
                    cell.send_pending();
                }
                self.active_cells.insert(key, cell);
            }
            Some(CompletionState::Completed { error_text }) if !killed => {
                self.finish(worker, cell, Some(error_text));
            }
            Some(_) => self.finish(worker, cell, /*completion*/ None),
            None => {
                self.recycle_when_empty = true;
                self.finish(worker, cell, /*completion*/ None);
            }
        }
    }

    fn finish(
        &mut self,
        worker: &WorkerSlot,
        mut cell: ActiveCell,
        completion: Option<Option<String>>,
    ) {
        let killed = close(worker, &cell.link);
        let mut state = cell.state.take().expect("finished cell has state");
        let external_bytes = state.external_bytes;
        self.recycle_when_empty |= state.exit_requested;
        let events = cell.events.clone();
        if let Some(error_text) = completion.filter(|_| !killed) {
            let _ = events.blocking_send(RuntimeEvent::Result {
                stored_value_writes: std::mem::take(&mut state.stored_value_writes),
                error_text: error_text.filter(|_| !state.exit_requested),
            });
        }
        drop(state);
        drop(cell);
        drop(events); // Close a terminated cell's event stream before cleanup.
        self.cells_since_collection += 1;
        if let Some(isolate) = self.isolate.as_mut() {
            let stats = isolate.get_heap_statistics();
            let used = stats
                .used_heap_size()
                .saturating_add(stats.external_memory());
            self.recycle_when_empty |= used > RECYCLE_HEAP_BYTES;
            if self.active_cells.is_empty() && self.recycle_when_empty {
                self.next_context = None;
                worker.execution.lock().unwrap().isolate_handle = None;
                self.isolate = None;
                self.cells_since_collection = 0;
                self.recycle_when_empty = false;
            } else if used >= COLLECT_HEAP_BYTES
                || external_bytes >= COLLECT_EXTERNAL_BYTES
                || stats.external_memory() >= COLLECT_EXTERNAL_BYTES
                || self.cells_since_collection >= COLLECT_INTERVAL_CELLS
            {
                self.collect();
            }
        }
    }

    pub(super) fn collect(&mut self) {
        if let Some(isolate) = self.isolate.as_mut() {
            isolate.low_memory_notification();
            self.cells_since_collection = 0;
        }
    }

    pub(super) fn prepare_next(&mut self) {
        if self.next_context.is_none()
            && let Some(isolate) = self.isolate.as_mut()
        {
            self.next_context = fresh_context(isolate).ok();
        }
    }
}

fn close(worker: &WorkerSlot, link: &CellLink) -> bool {
    let mut route = link.routing.lock().unwrap();
    route.closed = true;
    route.pending_commands.clear();
    let killed = worker
        .execution
        .lock()
        .unwrap()
        .terminated_cells
        .remove(&link.key);
    worker.release_cell();
    killed
}

impl ActiveCell {
    fn send_pending(&mut self) {
        self.paused = self.pending_mode == PendingRuntimeMode::PauseUntilResumed;
        let _ = self.events.blocking_send(RuntimeEvent::Pending);
    }

    fn run_turn(&mut self, isolate: &mut v8::OwnedIsolate, turn: Turn<'_>) -> CompletionState {
        let _tokio = self.tokio.enter();
        v8::scope!(let scope, isolate);
        let context = v8::Local::new(scope, &self.context);
        let default_queue = context
            .get_microtask_queue()
            .expect("parked cell has the default queue");
        context.set_microtask_queue(&self.queue);
        let result = {
            let scope = &mut v8::ContextScope::new(scope, context);
            scope.set_slot(self.state.take().expect("parked cell has state"));
            let result = catch_unwind(AssertUnwindSafe(|| {
                match turn {
                    Turn::Start(source, preloads) => {
                        globals::run_tool_preloads(scope, preloads)?;
                        self.pending_promise = module_loader::evaluate_main_module(scope, source)?;
                    }
                    Turn::Command(command) => match command {
                        RuntimeCommand::ToolResponse { id, result } => {
                            module_loader::resolve_tool_response(scope, &id, Ok(result))?
                        }
                        RuntimeCommand::ToolError { id, error_text } => {
                            module_loader::resolve_tool_response(scope, &id, Err(error_text))?
                        }
                        RuntimeCommand::TimeoutFired { id } => {
                            timers::invoke_timeout_callback(scope, id)?
                        }
                        RuntimeCommand::ObservePendingFrontier => {}
                        RuntimeCommand::Terminate => {
                            unreachable!("termination bypasses JavaScript turns")
                        }
                    },
                }
                Ok::<_, String>(module_loader::completion_state(
                    scope,
                    self.pending_promise.as_ref(),
                ))
            }));
            self.state = scope.remove_slot::<RuntimeState>();
            result
        };
        // Always detach before parking or dropping the queue, even on Rust unwind.
        context.set_microtask_queue(default_queue);
        match result.unwrap_or_else(|panic| resume_unwind(panic)) {
            Ok(state) => state,
            Err(error_text) => CompletionState::Completed {
                error_text: Some(error_text),
            },
        }
    }
}

fn fresh_context(isolate: &mut v8::OwnedIsolate) -> Result<v8::Global<v8::Context>, String> {
    v8::scope!(let scope, isolate);
    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);
    globals::install_globals(scope)?;
    Ok(v8::Global::new(scope, context))
}
