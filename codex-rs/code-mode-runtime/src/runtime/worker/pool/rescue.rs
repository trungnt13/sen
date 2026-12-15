use std::sync::MutexGuard;
use std::sync::mpsc;
use std::thread;
use std::time::Instant;

use super::OVERFLOW_RESCUE_DELAY;
use super::POOL;
use super::PoolState;
use super::WorkerSlot;
use super::worker_loop;

pub(super) fn arm_rescue(mut pool: MutexGuard<'_, PoolState>) {
    if pool.rescue_armed {
        return;
    }
    let Some(cell) = pool.pending_new_cells.front() else {
        return;
    };
    let mut deadline = cell.enqueued_at + OVERFLOW_RESCUE_DELAY;
    pool.rescue_armed = true;
    drop(pool);
    if let Err(error) = thread::Builder::new()
        .name("code-mode-rescue".into())
        .spawn(move || {
            loop {
                thread::sleep(deadline.saturating_duration_since(Instant::now()));
                let Some(next) = rescue_due_cells() else {
                    break;
                };
                deadline = next;
            }
        })
    {
        let mut pool = POOL.lock().unwrap();
        pool.rescue_armed = false;
        let abandoned = std::mem::take(&mut pool.pending_new_cells);
        drop(pool);
        for cell in abandoned {
            cell.fail(&error);
        }
    }
}

fn rescue_due_cells() -> Option<Instant> {
    loop {
        let mut pool = POOL.lock().unwrap();
        let Some(front) = pool.pending_new_cells.front() else {
            pool.rescue_armed = false;
            return None;
        };
        let deadline = front.enqueued_at + OVERFLOW_RESCUE_DELAY;
        if Instant::now() < deadline {
            pool.rescue_armed = true;
            return Some(deadline);
        }
        let cell = pool.pending_new_cells.pop_front().unwrap();
        if let Some(index) = pool.workers.iter().position(WorkerSlot::can_admit) {
            pool.workers[index].claim(cell);
            continue;
        }
        drop(pool);
        let (sender, receiver) = mpsc::channel();
        match thread::Builder::new().spawn(move || {
            if let Ok(first) = receiver.recv() {
                worker_loop(/*id*/ None, receiver, first);
            }
        }) {
            Ok(_) => {
                let _ = cell.assign_and_send(&sender);
            }
            Err(error) => cell.fail(&error),
        }
    }
}
