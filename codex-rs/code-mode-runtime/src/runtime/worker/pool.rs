mod rescue;

use std::cmp::Reverse;
use std::collections::HashMap;
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::MutexGuard;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;
use std::time::Instant;

use super::CellRoute;
use super::Mailbox;
use super::RuntimeEvent;
use super::RuntimeJob;
use super::Termination;
use super::WorkerMessage;
use super::worker_loop;
use rescue::arm_rescue;

const MAX_PARKED_PER_WORKER: usize = 32;
const MIN_IDLE_WORKERS: usize = 1;
const IDLE_GC_DELAY: Duration = Duration::from_millis(/*millis*/ 300);
const IDLE_RETIRE_DELAY: Duration = Duration::from_secs(/*secs*/ 30);

const BASE_POOL_WORKERS: usize = 4;
const MAX_POOL_WORKERS: usize = 5;
const OVERFLOW_RESCUE_DELAY: Duration = Duration::from_millis(/*millis*/ 25);
const HEAVY_WORKER_WINDOW: Duration = Duration::from_millis(/*millis*/ 250);

static ACTIVE_WORKERS: AtomicUsize = AtomicUsize::new(0);

static POOL: Mutex<PoolState> = Mutex::new(PoolState {
    workers: Vec::new(),
    seq: 0,
    pending_new_cells: VecDeque::new(),
    rescue_armed: false,
});

struct PoolState {
    workers: Vec<WorkerSlot>,
    seq: u64,
    pending_new_cells: VecDeque<QueuedCell>,
    rescue_armed: bool,
}

impl PoolState {
    fn spawn_worker(&mut self, cell: QueuedCell) -> Result<(), String> {
        self.seq += 1;
        let id = self.seq;
        let (sender, receiver) = mpsc::channel();
        let Some(first) = cell.assign(&sender) else {
            return Ok(());
        };
        thread::Builder::new()
            .spawn(move || {
                let _slot = RemoveWorker(id);
                worker_loop(Some(id), receiver, first);
            })
            .map_err(|error| error.to_string())?;
        self.workers.push(WorkerSlot {
            id,
            sender,
            running: true,
            collecting: None,
            heavy_until: None,
            parked: 0,
            last_active_seq: id,
        });
        ACTIVE_WORKERS.store(self.workers.len(), Ordering::Relaxed);
        Ok(())
    }

    fn remove_worker(&mut self, id: u64) {
        self.workers.retain(|slot| slot.id != id);
        ACTIVE_WORKERS.store(self.workers.len(), Ordering::Relaxed);
    }

    fn has_non_heavy_capacity(&self, now: Instant) -> bool {
        self.workers
            .iter()
            .any(|slot| !slot.is_heavy(now) && slot.parked < MAX_PARKED_PER_WORKER)
    }

    fn has_clean_heavy(&self, now: Instant) -> bool {
        self.workers
            .iter()
            .any(|slot| slot.is_heavy(now) && slot.parked == 0)
    }
}

struct QueuedCell {
    route: Arc<CellRoute>,
    job: RuntimeJob,
    enqueued_at: Instant,
}

impl QueuedCell {
    fn assign(self, sender: &mpsc::Sender<WorkerMessage>) -> Option<WorkerMessage> {
        self.route
            .assign(sender)
            .then_some(WorkerMessage::Run(self.route.id, self.job))
    }

    fn assign_and_send(self, sender: &mpsc::Sender<WorkerMessage>) -> Result<bool, ()> {
        let Self {
            route,
            job,
            enqueued_at,
        } = self;
        match route.assign_and_send(sender, job) {
            Ok(assigned) => Ok(assigned),
            Err(mpsc::SendError(WorkerMessage::Run(_, job))) => {
                Self {
                    route,
                    job,
                    enqueued_at,
                }
                .fail("worker mailbox is closed");
                Err(())
            }
            Err(mpsc::SendError(WorkerMessage::Cell(..))) => unreachable!("sent a Run message"),
        }
    }

    fn fail(self, error: impl std::fmt::Display) {
        if self.route.cancel_unassigned() {
            *self.job.termination.lock().unwrap() = Termination::Finished;
            let _ = self.job.events.try_send(RuntimeEvent::Result {
                stored_value_writes: HashMap::new(),
                error_text: Some(format!("failed to start code-mode worker thread: {error}")),
            });
        }
    }
}

pub(super) enum CollectKind {
    Routine,
    Urgent,
}

struct WorkerSlot {
    id: u64,
    sender: mpsc::Sender<WorkerMessage>,
    running: bool,
    collecting: Option<CollectKind>,
    heavy_until: Option<Instant>,
    parked: usize,
    last_active_seq: u64,
}

impl WorkerSlot {
    fn is_heavy(&self, now: Instant) -> bool {
        self.heavy_until.is_some_and(|until| now < until)
    }

    fn can_admit(&self) -> bool {
        !self.running && self.collecting.is_none() && self.parked < MAX_PARKED_PER_WORKER
    }

    fn claim(&mut self, cell: QueuedCell) {
        // A disconnected slot is retired by its worker's exit guard.
        self.running = !matches!(cell.assign_and_send(&self.sender), Ok(false));
    }
}

pub(super) fn worker_count() -> usize {
    ACTIVE_WORKERS.load(Ordering::Relaxed)
}

pub(super) fn mark_heavy(id: u64) {
    let mut pool = POOL.lock().unwrap();
    let slot = pool.workers.iter_mut().find(|slot| slot.id == id).unwrap();
    slot.heavy_until = Some(Instant::now() + HEAVY_WORKER_WINDOW);
}

pub(super) fn dispatch(route: Arc<CellRoute>, job: RuntimeJob) -> Result<(), String> {
    let mut pool = POOL.lock().unwrap();
    let can_spawn_eager = pool.workers.len() < BASE_POOL_WORKERS;
    let can_spawn = can_spawn_eager
        || (pool.workers.len() < MAX_POOL_WORKERS
            && (pool
                .workers
                .iter()
                .all(|slot| slot.parked >= MAX_PARKED_PER_WORKER)
                || pool.workers.iter().any(|slot| {
                    matches!(slot.collecting, Some(CollectKind::Urgent)) && slot.parked > 0
                })));
    let prefer_clean = job.prefer_clean_worker.load(Ordering::Relaxed);
    let now = Instant::now();
    let reserve_heavy = pool.has_non_heavy_capacity(now);
    let has_clean_heavy = pool.has_clean_heavy(now);
    let cell = QueuedCell {
        route,
        job,
        enqueued_at: now,
    };
    let reusable = pool
        .workers
        .iter()
        .filter(|slot| {
            slot.can_admit()
                && (!can_spawn_eager || slot.parked == 0)
                && (prefer_clean || !reserve_heavy || !slot.is_heavy(now))
                && (!prefer_clean || !has_clean_heavy || slot.parked == 0)
        })
        .min_by_key(|slot| {
            (
                prefer_clean && slot.parked > 0,
                prefer_clean != slot.is_heavy(now),
                slot.parked,
                Reverse(slot.last_active_seq),
            )
        })
        .or_else(|| {
            if !can_spawn || pool.workers.iter().any(|slot| slot.running) {
                return None;
            }
            pool.workers
                .iter()
                .filter(|slot| slot.collecting.is_some() && slot.parked == 0)
                .max_by_key(|slot| slot.last_active_seq)
        })
        .map(|slot| slot.id);
    if let Some(id) = reusable {
        let slot = pool.workers.iter_mut().find(|slot| slot.id == id).unwrap();
        // Claim and enqueue under the same lock used to publish the next idle state.
        slot.claim(cell);
        return Ok(());
    }

    if can_spawn {
        return pool.spawn_worker(cell);
    }

    pool.pending_new_cells.push_back(cell);
    arm_rescue(pool);
    Ok(())
}

pub(super) fn cancel_queued(id: u64) {
    let mut pool = POOL.lock().unwrap();
    if let Some(index) = pool
        .pending_new_cells
        .iter()
        .position(|cell| cell.route.id == id)
    {
        let cell = pool.pending_new_cells.remove(index);
        drop(pool);
        drop(cell);
    }
}

struct RemoveWorker(u64);

impl Drop for RemoveWorker {
    fn drop(&mut self) {
        let mut pool = POOL.lock().unwrap();
        pool.remove_worker(self.0);
    }
}

pub(super) fn begin_collect(id: u64, parked: usize, kind: CollectKind) {
    let mut pool = POOL.lock().unwrap();
    pool.seq += 1;
    let seq = pool.seq;
    let slot = pool.workers.iter_mut().find(|slot| slot.id == id).unwrap();
    slot.running = false;
    slot.collecting = Some(kind);
    slot.parked = parked;
    slot.last_active_seq = seq;
}

pub(super) fn finish_collect(
    id: u64,
    parked: usize,
    mailbox: &mut Mailbox,
) -> Option<WorkerMessage> {
    let mut pool = POOL.lock().unwrap();
    let slot = pool.workers.iter_mut().find(|slot| slot.id == id).unwrap();
    slot.collecting = None;
    if slot.running {
        drop(pool);
        let first = mailbox
            .try_next()
            .or_else(|| mailbox.receiver.recv().ok())?;
        return reserved_run(mailbox, first);
    }
    take_work_or_publish_idle(pool, id, parked, mailbox)
}

pub(super) fn next_or_publish_idle(
    id: u64,
    parked: usize,
    mailbox: &mut Mailbox,
) -> Option<WorkerMessage> {
    take_work_or_publish_idle(POOL.lock().unwrap(), id, parked, mailbox)
}

fn take_work_or_publish_idle(
    mut pool: MutexGuard<'_, PoolState>,
    id: u64,
    parked: usize,
    mailbox: &mut Mailbox,
) -> Option<WorkerMessage> {
    let index = pool.workers.iter().position(|slot| slot.id == id).unwrap();
    if let Some(message) = mailbox.try_next() {
        pool.workers[index].running = true;
        return Some(message);
    }
    if parked < MAX_PARKED_PER_WORKER && !pool.pending_new_cells.is_empty() {
        let now = Instant::now();
        let heavy = pool.workers[index].is_heavy(now);
        let reserve_heavy = parked == 0 && heavy && pool.has_non_heavy_capacity(now);
        let reserve_parked = parked > 0 && !heavy && pool.has_clean_heavy(now);
        while let Some(queued_index) = pool.pending_new_cells.iter().position(|cell| {
            let prefer_clean = cell.job.prefer_clean_worker.load(Ordering::Relaxed);
            (!reserve_heavy || prefer_clean) && (!reserve_parked || !prefer_clean)
        }) {
            let cell = pool.pending_new_cells.remove(queued_index).unwrap();
            let slot = &mut pool.workers[index];
            if let Some(message) = cell.assign(&slot.sender) {
                slot.running = true;
                return Some(message);
            }
        }
    }
    pool.seq += 1;
    let seq = pool.seq;
    let slot = &mut pool.workers[index];
    slot.running = false;
    slot.parked = parked;
    slot.last_active_seq = seq;
    None
}

pub(super) fn can_prewarm(mailbox: &mut Mailbox) -> bool {
    let pool = POOL.lock().unwrap();
    if !pool.pending_new_cells.is_empty() || !mailbox.deferred.is_empty() {
        return false;
    }
    if let Ok(message) = mailbox.receiver.try_recv() {
        mailbox.deferred.push_back(message);
        return false;
    }
    true
}

pub(super) fn wait_for_work(
    id: u64,
    parked: usize,
    mailbox: &mut Mailbox,
    collect: impl FnOnce(),
) -> Option<WorkerMessage> {
    let deadline = Instant::now() + IDLE_RETIRE_DELAY;
    let first = match mailbox
        .try_next()
        .map_or_else(|| mailbox.receiver.recv_timeout(IDLE_GC_DELAY), Ok)
    {
        Ok(message) => message,
        Err(mpsc::RecvTimeoutError::Disconnected) => return None,
        Err(mpsc::RecvTimeoutError::Timeout) => {
            let mut pool = POOL.lock().unwrap();
            let slot = pool.workers.iter().find(|slot| slot.id == id).unwrap();
            let claimed = slot.running;
            if !claimed && parked == 0 {
                let idle = pool
                    .workers
                    .iter()
                    .filter(|slot| !slot.running && slot.collecting.is_none() && slot.parked == 0);
                let idle_count = idle.clone().count();
                let newest = idle.max_by_key(|slot| slot.last_active_seq);
                if idle_count > MIN_IDLE_WORKERS && newest.is_some_and(|slot| slot.id != id) {
                    pool.remove_worker(id);
                    return None;
                }
            }
            drop(pool);
            if !claimed {
                collect();
            }
            if claimed || parked != 0 {
                mailbox.receiver.recv().ok()?
            } else {
                match mailbox
                    .receiver
                    .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                {
                    Ok(message) => message,
                    Err(mpsc::RecvTimeoutError::Disconnected) => return None,
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        let mut pool = POOL.lock().unwrap();
                        let slot = pool.workers.iter().find(|slot| slot.id == id).unwrap();
                        if !slot.running {
                            pool.remove_worker(id);
                            return None;
                        }
                        drop(pool);
                        mailbox.receiver.recv().ok()?
                    }
                }
            }
        }
    };
    let claimed = {
        let mut pool = POOL.lock().unwrap();
        let slot = pool.workers.iter_mut().find(|slot| slot.id == id).unwrap();
        std::mem::replace(&mut slot.running, true)
    };
    if !claimed {
        return Some(first);
    }

    reserved_run(mailbox, first)
}

fn reserved_run(mailbox: &mut Mailbox, mut next: WorkerMessage) -> Option<WorkerMessage> {
    // Dispatch won the idle slot. Run its reserved job first, otherwise an
    // older parked-cell resume could start spinning and block the admitted job.
    while !matches!(next, WorkerMessage::Run(..)) {
        mailbox.deferred.push_back(next);
        next = mailbox.receiver.recv().ok()?;
    }
    Some(next)
}

pub(super) fn trim_process_heap() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        unsafe extern "C" {
            fn malloc_trim(pad: usize) -> std::ffi::c_int;
        }
        // SAFETY: glibc's malloc_trim is thread-safe.
        unsafe {
            malloc_trim(/*pad*/ 0)
        };
    }
}
