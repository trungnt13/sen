use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::sync::mpsc;

use super::CellInput;
use super::RuntimeCommand;
use super::RuntimeControlCommand;
use super::RuntimeJob;
use super::WorkerMessage;
use super::pool;

static NEXT_CELL_ID: AtomicU64 = AtomicU64::new(1);

pub(super) struct CellRoute {
    pub(super) id: u64,
    destination: Mutex<Destination>,
}

enum Destination {
    Queued(VecDeque<CellInput>),
    Assigned(mpsc::Sender<WorkerMessage>),
    Cancelled,
}

impl CellRoute {
    pub(super) fn new() -> Self {
        Self {
            id: NEXT_CELL_ID.fetch_add(/*val*/ 1, Ordering::Relaxed),
            destination: Mutex::new(Destination::Queued(VecDeque::new())),
        }
    }

    pub(super) fn handles(
        self: &Arc<Self>,
    ) -> (RuntimeCommandSender, RuntimeControlSender, TerminateHandle) {
        let command_tx =
            RuntimeCommandSender(CellSender::Worker(Arc::clone(self), CellInput::Command));
        let controls =
            RuntimeControlSender(CellSender::Worker(Arc::clone(self), CellInput::Control));
        let terminate = TerminateHandle {
            state: Arc::default(),
            controls: controls.clone(),
        };
        (command_tx, controls, terminate)
    }

    pub(super) fn assign(&self, sender: &mpsc::Sender<WorkerMessage>) -> bool {
        self.assign_with(sender, || Ok::<(), std::convert::Infallible>(()))
            .unwrap()
    }

    pub(super) fn assign_and_send(
        &self,
        sender: &mpsc::Sender<WorkerMessage>,
        job: RuntimeJob,
    ) -> Result<bool, mpsc::SendError<WorkerMessage>> {
        self.assign_with(sender, || sender.send(WorkerMessage::Run(self.id, job)))
    }

    fn assign_with<E>(
        &self,
        sender: &mpsc::Sender<WorkerMessage>,
        start: impl FnOnce() -> Result<(), E>,
    ) -> Result<bool, E> {
        let mut destination = self.destination.lock().unwrap();
        match &mut *destination {
            Destination::Queued(inputs) => {
                // Commit the Run before buffered commands and leave the route
                // unassigned if the receiver has already closed.
                start()?;
                for input in inputs.drain(..) {
                    let _ = sender.send(WorkerMessage::Cell(self.id, input));
                }
                *destination = Destination::Assigned(sender.clone());
                Ok(true)
            }
            Destination::Cancelled => Ok(false),
            Destination::Assigned(_) => unreachable!("a cell is assigned only once"),
        }
    }

    pub(super) fn cancel_unassigned(&self) -> bool {
        let mut destination = self.destination.lock().unwrap();
        if matches!(*destination, Destination::Queued(_)) {
            *destination = Destination::Cancelled;
            true
        } else {
            false
        }
    }

    fn send(&self, input: CellInput) -> Result<(), ()> {
        let mut destination = self.destination.lock().unwrap();
        match &mut *destination {
            Destination::Assigned(sender) => sender
                .send(WorkerMessage::Cell(self.id, input))
                .map_err(|_| ()),
            Destination::Queued(inputs) => {
                if matches!(
                    input,
                    CellInput::Command(RuntimeCommand::Terminate)
                        | CellInput::Control(RuntimeControlCommand::Terminate)
                ) {
                    *destination = Destination::Cancelled;
                    // Assignment takes the pool lock before the route lock.
                    drop(destination);
                    pool::cancel_queued(self.id);
                } else {
                    inputs.push_back(input);
                }
                Ok(())
            }
            Destination::Cancelled => Err(()),
        }
    }
}

#[derive(Clone)]
pub(crate) struct RuntimeCommandSender(CellSender<RuntimeCommand>);

#[derive(Clone)]
pub(crate) struct RuntimeControlSender(CellSender<RuntimeControlCommand>);

enum CellSender<T> {
    Worker(Arc<CellRoute>, fn(T) -> CellInput),
    #[cfg(test)]
    Direct(mpsc::Sender<T>),
}

impl<T> Clone for CellSender<T> {
    fn clone(&self) -> Self {
        match self {
            Self::Worker(route, wrap) => Self::Worker(Arc::clone(route), *wrap),
            #[cfg(test)]
            Self::Direct(sender) => Self::Direct(sender.clone()),
        }
    }
}

impl<T> CellSender<T> {
    fn send(&self, input: T) -> Result<(), ()> {
        match self {
            Self::Worker(route, wrap) => route.send(wrap(input)),
            #[cfg(test)]
            Self::Direct(sender) => sender.send(input).map_err(|_| ()),
        }
    }
}

impl RuntimeCommandSender {
    pub(crate) fn send(&self, command: RuntimeCommand) -> Result<(), ()> {
        self.0.send(command)
    }
}

impl RuntimeControlSender {
    pub(crate) fn send(&self, command: RuntimeControlCommand) -> Result<(), ()> {
        self.0.send(command)
    }
}

#[cfg(test)]
impl From<mpsc::Sender<RuntimeCommand>> for RuntimeCommandSender {
    fn from(sender: mpsc::Sender<RuntimeCommand>) -> Self {
        Self(CellSender::Direct(sender))
    }
}

#[cfg(test)]
impl From<mpsc::Sender<RuntimeControlCommand>> for RuntimeControlSender {
    fn from(sender: mpsc::Sender<RuntimeControlCommand>) -> Self {
        Self(CellSender::Direct(sender))
    }
}

/// A parked or finished cell must never interrupt the isolate running a sibling.
pub(crate) struct TerminateHandle {
    pub(super) state: Arc<Mutex<Termination>>,
    controls: RuntimeControlSender,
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
        let _ = self.controls.send(RuntimeControlCommand::Terminate);
        true
    }
}

impl Drop for TerminateHandle {
    fn drop(&mut self) {
        self.terminate_execution();
    }
}
