use super::*;
use chrono::NaiveDate;
use std::collections::VecDeque;
use std::io;
use std::io::prelude::*;
use std::path::Path;
use std::path::PathBuf;
use tokio_util::task::TaskTracker;

type E = Option<ReasoningEffort>;

/// v1 array: UTC ms, sample number, trigger, outcome, elapsed ms, baseline,
/// previous, selected, effective, HTTP attempted, baseline fallback.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct DecisionStep(
    pub i64,
    pub Option<u64>,
    pub System1Trigger,
    pub String,
    pub u64,
    pub E,
    pub E,
    pub E,
    pub E,
    pub bool,
    pub bool,
);
type Job = Box<dyn FnOnce() + Send>;
static WRITES: StdMutex<Option<VecDeque<Job>>> = StdMutex::new(None);
#[derive(Default)]
struct Writes {
    dropped: AtomicU64,
    warned: AtomicBool,
    pending: TaskTracker,
}

#[derive(Default, Debug)]
pub(in crate::session) struct Recorder {
    rows: Vec<DecisionStep>,
    model: String,
    number: u64,
    start: Option<Instant>,
    fallback: bool,
}
impl TurnContext {
    pub(crate) fn fallback(&self, used: bool) {
        let Some(lock) = &self.recorder else { return };
        lock.lock().unwrap_or_else(PoisonError::into_inner).fallback = used;
    }
    pub(super) fn skip_decision(&self, label: &str) {
        self.outcome(label, /*selected*/ None, /*http*/ false);
    }
    pub(in crate::session) fn finish_decision(
        &self,
        api: &DecisionApiOutcome,
        disposition: DecisionDisposition,
        error: Option<System1Error>,
        selected: E,
        http: bool,
    ) {
        use DecisionDisposition as D;
        use System1Error::*;
        let http = http && !matches!(error, Some(Credentials | InvalidRequest));
        let label = match (error, disposition) {
            (Some(Timeout), _) if matches!(api, DecisionApiOutcome::Success) => {
                "timeout_publication"
            }
            (Some(Timeout), _) if http => "timeout_api",
            (Some(Timeout), _) => "timeout_preparation",
            (Some(Http { status }), _) => {
                return self.outcome(format!("error_http_{status}"), selected, http);
            }
            (Some(Credentials), _) => "error_credentials",
            (Some(InvalidRequest), _) => "error_invalid_request",
            (Some(Transport | TransportDetails { .. }), _) => "error_transport",
            (Some(ResponseTooLarge), _) => "error_response_too_large",
            (Some(InvalidResponse), _) => "error_invalid_response",
            (Some(Rejected), _) => "error_rejected",
            (_, D::Applied) => "changed",
            (_, D::Selected) => "selected",
            (_, D::Unchanged) => "unchanged",
            (_, D::Cancelled) => "cancelled",
            (_, D::Superseded) => "superseded",
            (_, D::Rejected) => "rejected",
            (_, D::TargetUnavailable) if !http => "error_image",
            (_, D::TargetUnavailable | D::Warmup) => "target_unavailable",
        };
        self.outcome(label, selected, http);
    }
    pub(in crate::session) fn outcome(&self, label: impl Into<String>, selected: E, http: bool) {
        let Some(lock) = &self.recorder else { return };
        let mut r = lock.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(start) = r.start else { return };
        let Some(row) = r.rows.last_mut() else { return };
        let ms = start.elapsed().as_millis() as u64;
        (row.3, row.4, row.7, row.9) = (label.into(), ms, selected, http);
    }
}
impl Session {
    pub(crate) fn sampled(&self, step: &crate::session::step_context::StepContext, effort: E) {
        let t = &step.turn;
        self.record_step(t, /*trigger*/ None, &step.settings.model_info, effort);
    }
    pub(super) fn record_step(
        &self,
        t: &TurnContext,
        trigger: Option<System1Trigger>,
        model: &ModelInfo,
        effort: E,
    ) {
        use System1Trigger::*;
        let Some(lock) = &t.recorder else { return };
        let mut r = lock.lock().unwrap_or_else(PoisonError::into_inner);
        if trigger.is_some() || r.start.is_none() || r.model != model.slug {
            if trigger.is_none() && !self.system1_enabled(t.config.system1.enabled) {
                return;
            }
            if r.model != model.slug || r.rows.len() == 16 {
                self.write_steps(t, &mut r);
                r.model.clone_from(&model.slug);
            }
            let at = chrono::Utc::now().timestamp_millis();
            let reason = trigger.map_or("skip_no_selection", |_| "skip_busy");
            let trigger = trigger.unwrap_or(if r.number == 0 { TurnStart } else { ToolResult });
            r.rows.push(DecisionStep(
                at,
                None,
                trigger,
                reason.into(),
                0,
                None,
                None,
                None,
                None,
                false,
                false,
            ));
        }
        r.start = trigger.map(|_| Instant::now());
        let fallback = std::mem::take(&mut r.fallback);
        if trigger.is_some() {
            return;
        }
        r.number += 1;
        let num = r.number;
        let Some(row) = r.rows.last_mut() else { return };
        let base = t.extension_data.get::<System1Baseline>();
        let prior = t.extension_data.get::<System1ModelStepStarted>();
        (row.1, row.8) = (Some(num), effort);
        row.5 = base
            .map_or_else(|| t.reasoning_effort().cloned(), |v| v.0.clone())
            .or_else(|| model.default_reasoning_level.clone());
        row.6 = prior.and_then(|v| v.0.clone());
        row.10 = fallback && row.5 == row.8;
    }
    pub(in crate::session) fn write_steps(&self, t: &TurnContext, r: &mut Recorder) {
        if r.rows.is_empty() {
            return;
        }
        if let Some(start) = r.start.take()
            && let Some(row) = r.rows.last_mut()
            && row.3 == "interrupted"
        {
            row.4 = start.elapsed().as_millis() as u64;
        }
        let rows = std::mem::replace(&mut r.rows, Vec::with_capacity(16));
        let (id, turn, model) = (self.thread_id(), t.sub_id.clone(), r.model.clone());
        let backend = self.system1_decision_connection().map(|c| c.backend);
        let (config, tx) = (t.config.clone(), self.get_tx_event());
        let data = &self.services.thread_extension_data;
        let writes = data.get_or_init(Writes::default);
        let pending = writes.pending.token();
        let mut queue = WRITES.lock().unwrap_or_else(PoisonError::into_inner);
        let full = queue.as_ref().is_some_and(|q| q.len() >= 16);
        let job = move || {
            let _pending = pending;
            use Ordering::Relaxed;
            use codex_protocol::protocol::*;
            let dropped = writes.dropped.swap(/*val*/ 0, Relaxed);
            let backend = backend.as_deref().unwrap_or("unresolved");
            let budget = config.system1.decision_timeout_ms;
            let record = (id, &turn, model, backend, budget, dropped, &rows);
            if full || append(&config.codex_home, &record).is_err() {
                writes
                    .dropped
                    .fetch_add(rows.len() as u64 + dropped, Relaxed);
                if !writes.warned.swap(/*val*/ true, Relaxed) {
                    tracing::warn!("System1 decision recorder lost steps");
                    let message = "System1 decision recorder lost steps.".into();
                    let msg = EventMsg::Warning(WarningEvent { message });
                    let _ = tx.try_send(Event { id: turn, msg });
                }
            }
        };
        if full {
            return job();
        }
        if queue.is_none() {
            tokio::task::spawn_blocking(|| {
                let mut q = WRITES.lock().unwrap_or_else(PoisonError::into_inner);
                while let Some(job) = q.as_mut().and_then(VecDeque::pop_front) {
                    drop(q);
                    job();
                    q = WRITES.lock().unwrap_or_else(PoisonError::into_inner);
                }
                *q = None;
            });
        }
        queue.get_or_insert_default().push_back(Box::new(job));
    }
    pub(in crate::session) async fn drain_decision_writes(&self) {
        if let Some(writes) = self.services.thread_extension_data.get::<Writes>() {
            writes.pending.close();
            if tokio::time::timeout(Duration::from_secs(/*secs*/ 1), writes.pending.wait())
                .await
                .is_err()
            {
                tracing::warn!("System1 decision writes still pending at shutdown");
            }
        }
    }
}

fn append(home: &Path, record: &impl serde::Serialize) -> anyhow::Result<()> {
    let today = chrono::Utc::now().date_naive();
    let name = format!("v1-{today}.jsonl");
    let mut f = super::super::decision_log::open_log(home, "", &name)?;
    let len = f.metadata()?.len();
    let mut tail = *b"\n";
    f.seek(std::io::SeekFrom::Start(len.saturating_sub(1)))?;
    let _ = f.read(&mut tail)?;
    let mut bytes = vec![b'\n'; usize::from(tail != *b"\n")];
    serde_json::to_writer(&mut bytes, record)?;
    bytes.push(b'\n');
    let size = len + bytes.len() as u64;
    let limit = 32 * 1024 * 1024;
    anyhow::ensure!(size <= limit, "daily limit reached");
    // All writers lock today's file. Recheck older days only when today's
    // actual size exceeds the remaining budget or the file changes.
    static BUDGET: StdMutex<Option<(PathBuf, u64)>> = StdMutex::new(None);
    let path = home.join("system1").join(name);
    let mut budget = BUDGET.lock().unwrap_or_else(PoisonError::into_inner);
    if !budget
        .as_ref()
        .is_some_and(|(file, cap)| file == &path && size <= *cap)
    {
        let mut cap = limit;
        for (day, file) in decision_files(home)?.into_iter().rev() {
            if day >= today {
                continue;
            }
            let meta = file.symlink_metadata()?;
            if !meta.is_file() {
                continue;
            }
            if meta.len() > cap - size || (today - day).num_days() >= 30 {
                std::fs::remove_file(file)?;
            } else {
                cap -= meta.len();
            }
        }
        *budget = Some((path, cap));
    }
    Ok(f.write_all(&bytes)?)
}

pub fn decision_files(home: &Path) -> io::Result<Vec<(NaiveDate, PathBuf)>> {
    let dir = home.join("system1");
    match dir.symlink_metadata() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
        Ok(meta) if !meta.is_dir() => {
            return Err(io::Error::other("invalid System1 recorder directory"));
        }
        Ok(_) => {}
    }
    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        if let Some(name) = name.to_str()
            && let Ok(day) = NaiveDate::parse_from_str(name, "v1-%Y-%m-%d.jsonl")
            && name == format!("v1-{day}.jsonl")
        {
            files.push((day, entry.path()));
        }
    }
    files.sort_unstable();
    Ok(files)
}
