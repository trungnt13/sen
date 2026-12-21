use crate::Prompt;
use std::sync::Arc;
use std::sync::Mutex;
use tokio::sync::mpsc;
use tokio::sync::oneshot;

pub struct ClaudeSteering {
    sender: mpsc::Sender<oneshot::Receiver<Prompt>>,
    closed: Arc<Mutex<bool>>,
}

pub struct ClaudeSteeringReceiver {
    receiver: mpsc::Receiver<oneshot::Receiver<Prompt>>,
    closed: Arc<Mutex<bool>>,
    pending: Option<oneshot::Receiver<Prompt>>,
}

pub(crate) enum SteeringInput {
    Prompt(Prompt),
    Cancelled,
    Closed,
}

impl ClaudeSteering {
    pub fn channel() -> (Self, ClaudeSteeringReceiver) {
        let (sender, receiver) = mpsc::channel(/*buffer*/ 1);
        let closed = Arc::new(Mutex::new(/*t*/ false));
        (
            Self {
                sender,
                closed: Arc::clone(&closed),
            },
            ClaudeSteeringReceiver {
                receiver,
                closed,
                pending: None,
            },
        )
    }

    pub fn is_ready(&self) -> bool {
        !*self
            .closed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            && self.sender.capacity() > 0
    }

    /// Reserve delivery before recording input so native idle cannot close admission mid-write.
    pub fn reserve(&self) -> Option<oneshot::Sender<Prompt>> {
        let closed = self
            .closed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *closed {
            return None;
        }
        let (sender, receiver) = oneshot::channel();
        self.sender.try_send(receiver).ok()?;
        Some(sender)
    }
}

impl ClaudeSteeringReceiver {
    #[tracing::instrument(skip_all)]
    pub(crate) async fn recv(&mut self) -> SteeringInput {
        if self.pending.is_none() {
            self.pending = self.receiver.recv().await;
        }
        let Some(reservation) = self.pending.as_mut() else {
            return SteeringInput::Closed;
        };
        let delivered = reservation.await;
        self.pending = None;
        match delivered {
            Ok(prompt) => SteeringInput::Prompt(prompt),
            Err(_) => SteeringInput::Cancelled,
        }
    }

    pub(crate) fn close_at_idle(&mut self) -> bool {
        let mut closed = self
            .closed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.pending.is_some() || !self.receiver.is_empty() {
            return false;
        }
        *closed = true;
        true
    }
}
