use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::AtomicU8;
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::time::Duration;

use super::IDLE;
use super::MAX_IDLE_WORKERS;
use super::RETIRING;
use super::WorkerMessage;
use super::WorkerSlot;
use super::register_idle_worker;
use super::wait_until_claimed;

#[test]
fn idle_budget_retires_oldest_workers() {
    let mut idle = VecDeque::new();
    let workers: Vec<_> = (0..6)
        .map(|_| {
            let (sender, receiver) = mpsc::channel();
            let worker = Arc::new(WorkerSlot {
                sender,
                state: AtomicU8::new(IDLE),
            });
            register_idle_worker(&mut idle, &Arc::downgrade(&worker));
            (worker, receiver)
        })
        .collect();

    assert_eq!(idle.len(), MAX_IDLE_WORKERS);
    let cutoff = workers.len() - MAX_IDLE_WORKERS;
    for (worker, receiver) in &workers[..cutoff] {
        assert_eq!(worker.state.load(Ordering::Acquire), RETIRING);
        assert!(matches!(receiver.try_recv(), Ok(WorkerMessage::Retire)));
    }
    for (worker, receiver) in &workers[cutoff..] {
        assert_eq!(worker.state.load(Ordering::Acquire), IDLE);
        assert!(matches!(
            receiver.try_recv(),
            Err(mpsc::TryRecvError::Empty)
        ));
    }
}

#[test]
fn idle_deadline_retires_the_worker() {
    let (sender, receiver) = mpsc::channel();
    let worker = Arc::new(WorkerSlot {
        sender,
        state: AtomicU8::new(IDLE),
    });
    let message = wait_until_claimed(&Arc::downgrade(&worker), &receiver, Duration::ZERO, || {
        panic!("idle GC should not delay retirement")
    });

    assert!(message.is_none());
    assert_eq!(worker.state.load(Ordering::Acquire), RETIRING);
}
