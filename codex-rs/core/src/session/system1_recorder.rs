use super::*;
use std::collections::VecDeque;
use std::io::prelude::*;
type E = Option<ReasoningEffort>;
type T = Option<System1Trigger>;
type Row = (i64, Option<u64>, T, String, u64, E, E, E, E, bool, bool);
type Job = Box<dyn FnOnce() + Send>;
static WRITES: StdMutex<Option<VecDeque<Job>>> = StdMutex::new(None);
#[derive(Default)]
struct Loss(AtomicU64, AtomicBool);
#[derive(Default, Debug)]
pub(in crate::session) struct Recorder {
    rows: Vec<Row>,
    model: String,
    number: u64,
    start: Option<Instant>,
    fallback: bool,
}
impl TurnContext {
    pub(crate) fn fallback(&self, used: bool) {
        let Some(lock) = &self.recorder else { return };
        lock.lock().unwrap().fallback = used;
    }
    pub(super) fn skip_decision(&self, label: &str) {
        self.outcome(label, /*selected*/ None, /*http*/ false);
    }
    pub(in crate::session) fn outcome(&self, label: impl Into<String>, selected: E, http: bool) {
        let Some(lock) = &self.recorder else { return };
        let mut r = lock.lock().unwrap();
        let Some(start) = r.start else { return };
        let row = r.rows.last_mut().unwrap();
        let ms = start.elapsed().as_millis() as u64;
        (row.3, row.4, row.7, row.9) = (label.into(), ms, selected, http);
    }
}
impl Session {
    pub(crate) fn sampled(&self, step: &crate::session::step_context::StepContext, effort: E) {
        let t = &step.turn;
        self.record_step(t, /*trigger*/ None, &step.settings.model_info, effort);
    }
    pub(super) fn record_step(&self, t: &TurnContext, trigger: T, model: &ModelInfo, effort: E) {
        use System1Trigger::*;
        let Some(lock) = &t.recorder else { return };
        let mut r = lock.lock().unwrap();
        if trigger.is_some() || r.start.is_none() || r.model != model.slug {
            if trigger.is_none() && !self.system1_enabled(t.config.system1.enabled) {
                return;
            }
            if r.model != model.slug || r.rows.len() == 16 {
                self.write_steps(t, &mut r);
                r.model.clone_from(&model.slug);
            }
            let mut row = Row::default();
            row.0 = chrono::Utc::now().timestamp_millis();
            row.2 = trigger.or(Some(if r.number == 0 { TurnStart } else { ToolResult }));
            row.3 = trigger.map_or("skip_no_selection", |_| "skip_busy").into();
            r.rows.push(row);
        }
        r.start = trigger.map(|_| Instant::now());
        let fallback = std::mem::take(&mut r.fallback);
        if trigger.is_some() {
            return;
        }
        r.number += 1;
        let num = r.number;
        let row = r.rows.last_mut().unwrap();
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
        r.start = None;
        let rows = std::mem::replace(&mut r.rows, Vec::with_capacity(16));
        let (id, turn, model) = (self.thread_id(), t.sub_id.clone(), r.model.clone());
        let backend = self.system1_decision_connection().map(|c| c.backend);
        let (config, tx) = (t.config.clone(), self.get_tx_event());
        let data = &self.services.thread_extension_data;
        let lost = data.get_or_init(Loss::default);
        let mut queue = WRITES.lock().unwrap();
        let full = queue.as_ref().is_some_and(|q| q.len() >= 16);
        let job = move || {
            use Ordering::Relaxed;
            use codex_protocol::protocol::*;
            let dropped = lost.0.swap(/*val*/ 0, Relaxed);
            let backend = backend.as_deref().unwrap_or("unresolved");
            let budget = config.system1.decision_timeout_ms;
            let record = (id, &turn, model, backend, budget, dropped, &rows);
            if full || append(&config.codex_home, &record).is_err() {
                lost.0.fetch_add(rows.len() as u64 + dropped, Relaxed);
                if !lost.1.swap(/*val*/ true, Relaxed) {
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
                let mut q = WRITES.lock().unwrap();
                while let Some(job) = q.as_mut().unwrap().pop_front() {
                    drop(q);
                    job();
                    q = WRITES.lock().unwrap();
                }
                *q = None;
            });
        }
        queue.get_or_insert_default().push_back(Box::new(job));
    }
}
fn append(home: &std::path::Path, record: &impl serde::Serialize) -> anyhow::Result<()> {
    let today = chrono::Utc::now().date_naive();
    let mut f = super::super::decision_log::open_log(home, "", &format!("v1-{today}.jsonl"))?;
    let len = f.metadata()?.len();
    let mut tail = [b'\n'];
    f.seek(std::io::SeekFrom::Start(len.saturating_sub(1)))?;
    let _ = f.read(&mut tail)?;
    let mut bytes = vec![b'\n'; usize::from(tail != *b"\n")];
    serde_json::to_writer(&mut bytes, record)?;
    bytes.push(b'\n');
    let mut size = len + bytes.len() as u64;
    let limit = 32 * 1024 * 1024;
    anyhow::ensure!(size <= limit, "daily limit reached");
    let paths = std::fs::read_dir(home.join("system1"))?;
    let mut files = paths.collect::<Result<Vec<_>, _>>()?;
    files.sort_by_key(|e| std::cmp::Reverse(e.file_name()));
    for e in files {
        let s = e.file_name().to_string_lossy().into_owned();
        if let Ok(d) = chrono::NaiveDate::parse_from_str(&s, "v1-%Y-%m-%d.jsonl")
            && d < today
            && s == format!("v1-{d}.jsonl")
            && e.file_type()?.is_file()
        {
            size += e.metadata()?.len();
            if size > limit || (today - d).num_days() >= 30 {
                std::fs::remove_file(e.path())?;
            }
        }
    }
    Ok(f.write_all(&bytes)?)
}
