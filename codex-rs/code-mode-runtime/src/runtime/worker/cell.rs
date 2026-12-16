use std::collections::VecDeque;
use std::panic::AssertUnwindSafe;
use std::panic::catch_unwind;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;

use super::CellInput;
use super::Engine;
use super::RuntimeJob;
use super::Termination;
use crate::TaskFailureHandler;
use crate::ToolPreload;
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
use crate::session_runtime::CreateCellRequest;

pub(super) struct Cell {
    realm: Option<Realm>,
    start: Option<(String, &'static [ToolPreload])>,
    pub(super) events: RuntimeEventSender,
    pub(super) termination: Arc<Mutex<Termination>>,
    pub(super) task_failure_handler: Option<TaskFailureHandler>,
    pub(super) queued_commands: VecDeque<RuntimeCommand>,
    pub(super) paused: bool,
    pub(super) ever_parked: bool,
    pub(super) prefer_clean_worker: Arc<AtomicBool>,
    pending_mode: PendingRuntimeMode,
    state: Option<RuntimeState>,
    tokio: tokio::runtime::Handle,
}

struct Realm {
    context: v8::Global<v8::Context>,
    queue: v8::MicrotaskQueueHandle,
    pending_promise: Option<v8::Global<v8::Promise>>,
}

pub(super) enum Turn {
    Start,
    Command(RuntimeCommand),
    ResumeEmpty,
}

pub(super) enum Outcome {
    Pending,
    Cancelled,
    Completed { event: RuntimeEvent, recycle: bool },
}

impl Cell {
    pub(super) fn new(job: RuntimeJob) -> Self {
        let CreateCellRequest {
            source,
            tool_preloads,
            enabled_tools,
            tool_call_id,
            output_truncation: _,
        } = job.request;
        let state = RuntimeState {
            event_tx: job.events.clone(),
            pending_tool_calls: Default::default(),
            pending_timeouts: Default::default(),
            stored_values: job.stored_values,
            stored_value_writes: Default::default(),
            enabled_tools,
            next_tool_call_id: 1,
            next_timeout_id: 1,
            tool_call_id,
            runtime_command_tx: job.command_tx,
            exit_requested: false,
            external_bytes: 0,
        };
        Self {
            realm: None,
            start: Some((source, tool_preloads)),
            events: job.events,
            termination: job.termination,
            task_failure_handler: job.task_failure_handler,
            queued_commands: VecDeque::new(),
            paused: false,
            ever_parked: false,
            prefer_clean_worker: job.prefer_clean_worker,
            pending_mode: job.pending_mode,
            state: Some(state),
            tokio: job.tokio,
        }
    }

    pub(super) fn accept(&mut self, input: CellInput) -> Option<Turn> {
        match input {
            CellInput::Command(RuntimeCommand::Terminate)
            | CellInput::Control(RuntimeControlCommand::Terminate) => {
                return Some(Turn::Command(RuntimeCommand::Terminate));
            }
            CellInput::Command(command) => {
                self.queued_commands.push_back(command);
                if self.paused {
                    return None;
                }
            }
            CellInput::Control(RuntimeControlCommand::Continue) => self.paused = false,
            CellInput::Control(RuntimeControlCommand::Resume) => {
                return Some(
                    self.queued_commands
                        .pop_front()
                        .map_or(Turn::ResumeEmpty, Turn::Command),
                );
            }
        }
        self.queued_commands.pop_front().map(Turn::Command)
    }

    pub(super) fn into_events(self) -> RuntimeEventSender {
        self.events
    }

    pub(super) fn step(&mut self, engine: &mut Engine, turn: Turn) -> Outcome {
        if matches!(turn, Turn::Command(RuntimeCommand::Terminate)) {
            return Outcome::Cancelled;
        }
        if self.realm.is_none() {
            if matches!(*self.termination.lock().unwrap(), Termination::Requested) {
                return Outcome::Cancelled;
            }
            let context = match engine.next_context.take() {
                Some(context) => context,
                None => {
                    match globals::fresh_context(&mut engine.isolate, &mut engine.cached_helpers) {
                        Ok(context) => context,
                        Err(error_text) => return self.finish_initialization_failure(error_text),
                    }
                }
            };
            let queue = v8::MicrotaskQueue::new(&mut engine.isolate, v8::MicrotasksPolicy::Auto);
            self.realm = Some(Realm {
                context,
                queue,
                pending_promise: None,
            });
        }
        let realm = self.realm.as_mut().unwrap();
        let _tokio = self.tokio.enter();
        v8::scope!(let scope, &mut engine.isolate);
        let context = v8::Local::new(scope, &realm.context);
        let default_queue = context
            .get_microtask_queue()
            .expect("parked context has its default queue");
        context.set_microtask_queue(&realm.queue);
        scope.set_slot(self.state.take().expect("inactive runtime state"));
        let run = {
            let mut termination = self.termination.lock().unwrap();
            if matches!(*termination, Termination::Requested) {
                false
            } else {
                *termination = Termination::InJs(scope.thread_safe_handle());
                true
            }
        };
        let result = run.then(|| {
            let scope = &mut v8::ContextScope::new(scope, context);
            catch_unwind(AssertUnwindSafe(|| {
                match turn {
                    Turn::Start => {
                        let (source, preloads) = self.start.take().expect("unstarted cell");
                        let _ = self.events.blocking_send(RuntimeEvent::Started);
                        if !preloads.is_empty() {
                            globals::run_tool_preloads(scope, preloads)?;
                        }
                        realm.pending_promise =
                            module_loader::evaluate_main_module(scope, &source)?;
                    }
                    Turn::ResumeEmpty => unreachable!(),
                    Turn::Command(command) => match command {
                        RuntimeCommand::ToolResponse { id, result } => {
                            module_loader::resolve_tool_response(scope, &id, Ok(result))?;
                        }
                        RuntimeCommand::ToolError { id, error_text } => {
                            module_loader::resolve_tool_response(scope, &id, Err(error_text))?;
                        }
                        RuntimeCommand::TimeoutFired { id } => {
                            timers::invoke_timeout_callback(scope, id)?;
                        }
                        RuntimeCommand::ObservePendingFrontier => {}
                        RuntimeCommand::Terminate => unreachable!(),
                    },
                }
                Ok(module_loader::completion_state(
                    scope,
                    realm.pending_promise.as_ref(),
                ))
            }))
        });
        let pending = matches!(result, Some(Ok(Ok(CompletionState::Pending))));
        let termination = {
            let mut termination = self.termination.lock().unwrap();
            let next = if pending && matches!(*termination, Termination::InJs(_)) {
                Termination::Parked
            } else {
                Termination::Finished
            };
            std::mem::replace(&mut *termination, next)
        };
        let mut state = scope
            .remove_slot::<RuntimeState>()
            .expect("active runtime state");
        let interrupted = matches!(termination, Termination::Interrupted);
        if interrupted || state.exit_requested {
            scope.cancel_terminate_execution();
        }
        // No context or microtasks from this cell may run in a subsequent turn.
        // V8 forbids changing the queue while the context is entered.
        context.set_microtask_queue(default_queue);
        let Some(result) = result else {
            self.state = Some(state);
            return Outcome::Cancelled;
        };
        let result = result.unwrap_or_else(|panic| std::panic::resume_unwind(panic));
        let error_text = match result {
            Ok(CompletionState::Pending) if !interrupted => {
                self.state = Some(state);
                return Outcome::Pending;
            }
            Ok(CompletionState::Pending) => None,
            Ok(CompletionState::Completed { error_text }) => error_text,
            Err(error_text) => Some(error_text),
        };
        let error_text = if state.exit_requested {
            None
        } else {
            error_text.or_else(|| interrupted.then(|| "unknown code mode exception".to_string()))
        };
        let event = RuntimeEvent::Result {
            stored_value_writes: std::mem::take(&mut state.stored_value_writes),
            error_text,
        };
        let recycle = interrupted || state.exit_requested;
        self.state = Some(state);
        Outcome::Completed { event, recycle }
    }

    pub(super) fn finish_initialization_failure(&self, error_text: String) -> Outcome {
        let previous = std::mem::replace(
            &mut *self.termination.lock().unwrap(),
            Termination::Finished,
        );
        if matches!(previous, Termination::Requested) {
            return Outcome::Cancelled;
        }
        Outcome::Completed {
            event: RuntimeEvent::Result {
                stored_value_writes: Default::default(),
                error_text: Some(error_text),
            },
            recycle: false,
        }
    }

    pub(super) fn mark_pending(&mut self) {
        self.ever_parked = true;
        self.prefer_clean_worker.store(false, Ordering::Relaxed);
        self.paused = self.pending_mode == PendingRuntimeMode::PauseUntilResumed;
    }

    pub(super) fn take_external_bytes(&mut self) -> usize {
        self.state
            .as_mut()
            .map_or(0, |state| std::mem::take(&mut state.external_bytes))
    }
}
