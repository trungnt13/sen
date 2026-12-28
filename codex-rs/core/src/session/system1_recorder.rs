use super::*;
use std::io::prelude::*;
use std::path::*;
use tokio_util::task::task_tracker::*;
type E = Option<ReasoningEffort>;
type T = Option<System1Trigger>;
type N = Option<u64>;
pub type Row = (i64, N, System1Trigger, String, u64, E, E, E, E, bool, bool);
type Budget = (PathBuf, u64);
type Job = Box<dyn FnOnce(Option<&mut Budget>) + Send>;
static WRITES: std::sync::LazyLock<async_channel::Sender<Job>> = std::sync::LazyLock::new(|| {
    let (tx, rx) = async_channel::bounded::<Job>(16);
    std::thread::spawn(move || {
        let mut budget = Budget::default();
        while let Ok(job) = rx.recv_blocking() {
            job(Some(&mut budget));
        }
    });
    tx
});
#[derive(Default, Debug)]
struct Writes(AtomicU64, AtomicBool, TaskTracker);
#[derive(Default, Debug)]
pub(in crate::session) struct Recorder {
    pending: Option<(Arc<Writes>, TaskTrackerToken)>,
    rows: Vec<Row>,
    model: String,
    number: u64,
    start: Option<Instant>,
    fallback: bool,
}
impl TurnContext {
    pub(in crate::session) fn rows(&self) -> Option<std::sync::MutexGuard<'_, Recorder>> {
        let lock = self.recorder.as_ref()?;
        Some(lock.lock().unwrap_or_else(PoisonError::into_inner))
    }
    pub(crate) fn fallback(&self, used: bool) {
        if let Some(mut r) = self.rows() {
            r.fallback = used;
        }
    }
    pub(super) fn skip_decision(&self, label: &str) {
        self.outcome(label, /*selected*/ None, /*http*/ false);
    }
    pub(in crate::session) fn outcome(&self, label: impl Into<String>, selected: E, http: bool) {
        let Some(mut r) = self.rows() else { return };
        let state = r.start.zip(r.rows.last_mut());
        let Some((start, row)) = state else { return };
        let ms = start.elapsed().as_millis() as u64;
        (row.3, row.4, row.7, row.9) = (label.into(), ms, selected, http);
    }
}
impl Session {
    pub(crate) fn sampled(&self, step: &crate::session::step_context::StepContext, effort: E) {
        let model = &step.settings.model_info;
        self.record_step(&step.turn, /*trigger*/ None, model, effort);
    }
    pub(super) fn record_step(&self, t: &TurnContext, trigger: T, model: &ModelInfo, effort: E) {
        use System1Trigger::*;
        let Some(mut r) = t.rows() else { return };
        if trigger.is_some() || r.start.is_none() || r.model != model.slug {
            if trigger.is_none() && !self.system1_enabled(t.config.system1.enabled) {
                return;
            }
            if r.rows.is_empty() || r.model != model.slug || r.rows.len() == 16 {
                self.write_steps(t, &mut r);
                let data = &self.services.thread_extension_data;
                let writes = data.get_or_init(Writes::default);
                r.pending = Some((writes.clone(), writes.2.token()));
                r.model.clone_from(&model.slug);
            }
            let at = chrono::Utc::now().timestamp_millis();
            let why = trigger.map_or("skip_no_selection", |_| "skip_busy").into();
            let src = trigger.unwrap_or(if r.number == 0 { TurnStart } else { ToolResult });
            let row = (at, None, src, why, 0, None, None, None, None, false, false);
            r.rows.push(row);
        }
        r.start = trigger.map(|_| Instant::now());
        let fallback = std::mem::take(&mut r.fallback);
        let None = trigger else { return };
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
        let job = r.pending.take().zip(r.rows.last_mut());
        let Some(((w, token), row)) = job else { return };
        if let Some(start) = r.start.take().filter(|_| row.3 == "interrupted") {
            row.4 = start.elapsed().as_millis() as u64;
        }
        let rows = std::mem::replace(&mut r.rows, Vec::with_capacity(16));
        let (id, turn, model) = (self.thread_id(), t.sub_id.clone(), r.model.clone());
        let backend = self.system1_decision_connection().map(|c| c.backend);
        let (config, tx) = (t.config.clone(), self.get_tx_event());
        let job = move |budget: Option<&mut Budget>| {
            let _pending = token;
            use Ordering::Relaxed;
            use codex_protocol::protocol::*;
            let dropped = w.0.swap(/*val*/ 0, Relaxed);
            let backend = backend.as_deref().unwrap_or("unresolved");
            let timeout = config.system1.decision_timeout_ms;
            let record = (id, &turn, model, backend, timeout, dropped, &rows);
            if budget.is_none_or(|b| append(&config.codex_home, &record, b).is_err()) {
                w.0.fetch_add(rows.len() as u64 + dropped, Relaxed);
                if !w.1.swap(/*val*/ true, Relaxed) {
                    let message = "System1 decision recorder lost steps.".into();
                    let msg = EventMsg::Warning(WarningEvent { message });
                    let _ = tx.try_send(Event { id: turn, msg });
                }
            }
        };
        if let Err(e) = WRITES.try_send(Box::new(job)) {
            e.into_inner()(/*budget*/ None);
        }
    }
    pub(in crate::session) async fn drain_decision_writes(&self) {
        let w = self.services.thread_extension_data.get::<Writes>();
        let Some(w) = w else { return };
        w.2.close();
        let wait = tokio::time::timeout(Duration::from_secs(1), w.2.wait());
        if wait.await.is_err() {
            tracing::warn!("System1 decision writes still pending at shutdown");
        }
    }
}
fn append(home: &Path, record: &impl serde::Serialize, budget: &mut Budget) -> anyhow::Result<()> {
    let today = chrono::Utc::now().date_naive();
    let mut f = super::super::decision_log::open_log(home, "", &format!("v1-{today}.jsonl"))?;
    let (len, mut tail) = (f.metadata()?.len(), *b"\n");
    f.seek(std::io::SeekFrom::Start(len.saturating_sub(1)))?;
    let _ = f.read(&mut tail)?;
    let mut bytes = vec![b'\n'; usize::from(tail != *b"\n")];
    serde_json::to_writer(&mut bytes, record)?;
    bytes.push(b'\n');
    let (size, mut cap) = (len + bytes.len() as u64, 32 << 20);
    anyhow::ensure!(size <= cap, "daily limit reached");
    let path = home.join(format!("v1-{today}.jsonl"));
    if path != budget.0 || size > budget.1 {
        for (day, file) in decision_files(home)?.into_iter().rev() {
            let meta = file.symlink_metadata()?;
            if day >= today || !meta.is_file() {
                continue;
            }
            if meta.len() > cap - size || (today - day).num_days() >= 30 {
                std::fs::remove_file(file)?;
            } else {
                cap -= meta.len();
            }
        }
        *budget = (path, cap);
    }
    Ok(f.write_all(&bytes)?)
}
pub fn decision_files(home: &Path) -> anyhow::Result<Vec<(chrono::NaiveDate, PathBuf)>> {
    let (dir, mut files) = (home.join("system1"), vec![]);
    anyhow::ensure!(!dir.is_symlink(), "unsafe System1 directory");
    if dir.try_exists()? {
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            let name = entry.file_name();
            let date = chrono::NaiveDate::parse_from_str(&name.to_string_lossy(), "v1-%F.jsonl");
            let Ok(d) = date else { continue };
            if name == format!("v1-{d}.jsonl").as_str() {
                files.push((d, entry.path()));
            }
        }
        files.sort_unstable();
    }
    Ok(files)
}
pub(in crate::session) fn failure(error: System1Error) -> String {
    use System1Error::*;
    match error {
        Timeout => "timeout_preparation",
        Http { status } => return format!("error_http_{status}"),
        Credentials => "error_credentials",
        InvalidRequest => "error_invalid_request",
        Transport | TransportDetails { .. } => "error_transport",
        ResponseTooLarge => "error_response_too_large",
        InvalidResponse => "error_invalid_response",
        Rejected => "error_rejected",
    }
    .into()
}
