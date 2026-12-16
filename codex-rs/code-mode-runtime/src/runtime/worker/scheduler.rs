//! Pool ownership and handoff. No V8 calls, parsing or blocking waits under the pool lock.

use std::collections::HashMap;
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::MutexGuard;
use std::sync::PoisonError;
use std::thread;
use std::time::Duration;
use std::time::Instant;

use super::RuntimeJob;
use super::Termination;
use super::worker_loop;
use crate::runtime::RuntimeEvent;
use crate::runtime::RuntimeEventSender;
use crate::runtime::admission;
use crate::runtime::admission::Admission;
use crate::runtime::admission::Lane;
use tokio::sync::mpsc;

static POOL: Mutex<Pool> = Mutex::new(Pool {
    last_session: None,
    workers: Vec::new(),
    backlog: VecDeque::new(),
});
const HANDOFF_LIMIT: Duration = Duration::from_millis(/*millis*/ 8);
const COLLECT_HEAP_BYTES: usize = 2 * 1024 * 1024;
const WARM_WORKERS: usize = 4;
const MAX_SHARED_CELLS: usize = 16;
const IDLE_GC_DELAY: Duration = Duration::from_millis(/*millis*/ 300);
const IDLE_RETIRE_DELAY: Duration = Duration::from_secs(/*secs*/ 30);

fn lock_pool() -> MutexGuard<'static, Pool> {
    POOL.lock().unwrap_or_else(PoisonError::into_inner)
}

// Handoff, timeout and cancellation compete for the same queued job.
// Only a drained worker may claim a job from this exclusive backlog.
struct Pool {
    last_session: Option<Arc<()>>,
    workers: Vec<Worker>,
    backlog: VecDeque<RuntimeJob>,
}

impl Pool {
    fn worker_mut(&mut self, id: thread::ThreadId) -> Option<&mut Worker> {
        self.workers.iter_mut().find(|w| w.thread.id() == id)
    }

    fn take_queued(&mut self, token: &Arc<Mutex<Termination>>) -> Option<RuntimeJob> {
        let index = self
            .backlog
            .iter()
            .position(|job| Arc::ptr_eq(&job.termination, token))?;
        self.backlog.remove(index)
    }

    // Start the oldest waiter immediately when no worker can make progress.
    fn ensure_progress(&mut self) {
        if self.backlog.is_empty() || self.workers.iter().any(|w| !w.blocked) {
            return;
        }
        while let Some(job) = self.backlog.pop_front() {
            if self.start_exclusive(job) {
                break;
            }
        }
    }

    fn start_exclusive(&mut self, job: RuntimeJob) -> bool {
        let events = job.events.clone();
        let Err(error) = start_worker(&mut self.workers, job, Lane::Exclusive) else {
            return true;
        };
        // No worker has run this job, so its channel is still empty.
        let result = RuntimeEvent::Result {
            stored_value_writes: HashMap::new(),
            error_text: Some(error),
        };
        match events {
            RuntimeEventSender::Legacy(tx) => {
                let _ = tx.send(result);
            }
            RuntimeEventSender::Bounded(tx) => {
                let _ = tx.try_send(result);
            }
        }
        false
    }
}

struct Worker {
    thread: thread::Thread,
    sender: mpsc::UnboundedSender<RuntimeJob>,
    // Includes newly admitted jobs, running JS and parked cells.
    live: usize,
    // All live cells are waiting on commands; no jobs are in the inbox.
    blocked: bool,
    // A worker publishes its result before reclaiming memory and
    // constructing the next realm. Prefer one already prepared.
    preparation: Preparation,
    missed_warmups: u8,
    lane: Lane,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Preparation {
    Ready,
    Warming,
    Collecting,
}

pub(super) enum Placement {
    Exclusive,
    Handoff(tokio::time::Instant),
    Shared {
        queued_at: Option<tokio::time::Instant>,
    },
}

pub(super) fn cancel_queued(token: &Arc<Mutex<Termination>>) {
    lock_pool().take_queued(token);
}

pub(super) fn dispatch(scheduling_key: Arc<()>, job: RuntimeJob) -> Result<Placement, String> {
    let mut pool = lock_pool();
    // Skip parsing only if we can dispatch under the same lock. During
    // cleanup a worker can look idle while an older job awaits handoff.
    let active = pool.workers.iter().filter(|w| w.live > 0);
    let busy = active.clone().count();
    let contended = busy >= 2
        && (busy == pool.workers.len()
            || (busy >= WARM_WORKERS && active.filter(|w| w.lane != Lane::Exclusive).count() < 2));
    let admission = if contended || !pool.backlog.is_empty() {
        drop(pool);
        let admission = admission::classify(&job.request);
        pool = lock_pool();
        admission
    } else {
        Admission::Immediate
    };

    pool.assign(scheduling_key, job, admission)
}

impl Pool {
    fn assign(
        &mut self,
        scheduling_key: Arc<()>,
        mut job: RuntimeJob,
        admission: Admission,
    ) -> Result<Placement, String> {
        let (lane, mut placement) = match admission {
            Admission::Share(lane) => (lane, Placement::Shared { queued_at: None }),
            Admission::Immediate | Admission::Handoff => (Lane::Exclusive, Placement::Exclusive),
        };

        self.workers.retain(|worker| !worker.sender.is_closed());
        // A parked realm cannot hand off its isolate until an external event.
        // Preserve FIFO during cleanup, even after the last runnable cell exits.
        let join_queue = matches!(admission, Admission::Handoff) && !self.backlog.is_empty();
        let can_wait = join_queue
            || (matches!(admission, Admission::Handoff)
                && self.workers.len() >= WARM_WORKERS
                && self.workers.iter().any(|w| w.live > 0 && !w.blocked));
        // Only overlap warmup across distinct callers. One fast session
        // (even with idle sessions open) should not keep two isolates alive.
        let switched = self
            .last_session
            .as_ref()
            .is_some_and(|last| !Arc::ptr_eq(last, &scheduling_key));
        self.last_session = Some(scheduling_key);
        let workers = &mut self.workers;
        // Separate explicit yields from foreground work. Collecting a
        // heap full of parked realms can stall unrelated short calls.
        let multiplex = lane != Lane::Exclusive
            && workers.iter().filter(|w| w.live > 0).count() >= WARM_WORKERS;
        let expand = switched
            && workers.len() == 1
            && workers[0].missed_warmups >= 2
            && workers[0].preparation != Preparation::Ready;
        if !join_queue
            && let Some(worker) = workers
                .iter_mut()
                .filter(|w| {
                    (!expand && w.live == 0)
                        || (multiplex && w.lane == lane && w.live < MAX_SHARED_CELLS)
                })
                .min_by_key(|w| (w.live, w.preparation))
        {
            match worker.sender.send(job) {
                Ok(()) => {
                    if worker.live == 0 {
                        worker.thread.unpark();
                    } else if let Placement::Shared { queued_at } = &mut placement {
                        *queued_at = Some(tokio::time::Instant::now());
                    }
                    worker.blocked = false;
                    worker.lane = lane;
                    worker.live += 1;
                    return Ok(placement);
                }
                Err(error) => job = error.0,
            }
        }
        if can_wait {
            let start = tokio::time::Instant::now();
            let token = Arc::clone(&job.termination);
            self.backlog.push_back(job);
            tokio::spawn(async move {
                tokio::time::sleep_until(start + HANDOFF_LIMIT).await;
                let mut pool = lock_pool();
                if let Some(job) = pool.take_queued(&token) {
                    pool.start_exclusive(job);
                }
            });
            return Ok(Placement::Handoff(start));
        }
        start_worker(workers, job, lane)?;
        Ok(placement)
    }
}

fn start_worker(workers: &mut Vec<Worker>, job: RuntimeJob, lane: Lane) -> Result<(), String> {
    let (sender, receiver) = mpsc::unbounded_channel();
    let handle = thread::Builder::new()
        .spawn(move || worker_loop(job, receiver))
        .map_err(|error| error.to_string())?;
    workers.push(Worker {
        thread: handle.thread().clone(),
        sender,
        live: 1,
        blocked: false,
        preparation: Preparation::Ready,
        missed_warmups: 0,
        lane,
    });
    Ok(())
}

pub(super) fn blocked(id: thread::ThreadId, parked: usize) {
    let mut pool = lock_pool();
    if let Some(worker) = pool.worker_mut(id) {
        worker.blocked = worker.live == parked;
    }
    pool.ensure_progress();
}

pub(super) fn resumed(id: thread::ThreadId) {
    if let Some(worker) = lock_pool().worker_mut(id) {
        worker.blocked = false;
    }
}

pub(super) enum Activity {
    Busy,
    Idle,
    Retire,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Collection {
    Skip,
    Critical,
    Full,
}

pub(super) struct Pressure {
    pub(super) heap_growth: usize,
    pub(super) collect: bool,
    pub(super) large_reply: bool,
    pub(super) has_isolate: bool,
}

pub(super) fn finish(id: thread::ThreadId, pressure: Pressure) -> (Activity, Collection) {
    let mut pool = lock_pool();
    let size = pool.workers.len();
    // Bound aggregate garbage as exclusive jobs expand the pool.
    let budget = if size > WARM_WORKERS {
        COLLECT_HEAP_BYTES / 4
    } else if size > 1 {
        COLLECT_HEAP_BYTES * 3 / 4
    } else {
        COLLECT_HEAP_BYTES
    };
    let Some(worker) = pool.worker_mut(id) else {
        return (Activity::Retire, Collection::Skip);
    };
    worker.live -= 1;
    let idle = worker.live == 0;
    let collection = if idle && size > WARM_WORKERS && pressure.large_reply {
        Collection::Full
    } else if pressure.collect || pressure.large_reply || pressure.heap_growth >= budget {
        Collection::Critical
    } else {
        Collection::Skip
    };
    if !idle {
        worker.preparation = Preparation::Ready;
        return (Activity::Busy, collection);
    }
    worker.preparation = if !pressure.has_isolate {
        Preparation::Ready
    } else if collection == Collection::Skip {
        Preparation::Warming
    } else {
        Preparation::Collecting
    };
    if pool.workers.iter().filter(|w| w.live == 0).count() > WARM_WORKERS {
        pool.workers.retain(|w| w.thread.id() != id);
        return (Activity::Retire, Collection::Skip);
    }
    (Activity::Idle, collection)
}

pub(super) fn wait_idle(
    id: thread::ThreadId,
    receiver: &mut mpsc::UnboundedReceiver<RuntimeJob>,
    collection: Collection,
    mut reclaim: impl FnMut(),
) -> Option<RuntimeJob> {
    {
        let mut pool = lock_pool();
        let has_backlog = !pool.backlog.is_empty();
        let worker = pool.worker_mut(id)?;
        worker.preparation = Preparation::Ready;
        worker.missed_warmups = if worker.live > 0 && collection == Collection::Skip {
            worker.missed_warmups.saturating_add(/*rhs*/ 1)
        } else {
            0
        };
        // Claim only after publishing the result and collecting garbage.
        // Until then the queued job must remain cancellable.
        if worker.live == 0 && has_backlog {
            worker.live = 1;
            worker.lane = Lane::Exclusive;
            return pool.backlog.pop_front();
        }
    }
    let start = Instant::now();
    let mut deadline = start + IDLE_GC_DELAY;
    loop {
        while receiver.is_empty() && Instant::now() < deadline {
            thread::park_timeout(deadline.saturating_duration_since(Instant::now()));
        }
        let mut pool = lock_pool();
        if let Ok(job) = receiver.try_recv() {
            return Some(job);
        }
        if pool.workers.len() > 1 || deadline == start + IDLE_RETIRE_DELAY {
            pool.workers.retain(|w| w.thread.id() != id);
            return None;
        }
        drop(pool);
        reclaim();
        deadline = start + IDLE_RETIRE_DELAY;
    }
}
