use super::*;
use crate::session::step_context::StepContext;
use chrono::Utc;
use std::collections::VecDeque;
use std::io::Write;
use std::sync::Mutex;

type Effort = Option<ReasoningEffort>;
type Outcome = std::borrow::Cow<'static, str>;
#[derive(Debug, Default, serde::Deserialize)]
pub struct Step {
    pub timestamp: i64,
    pub number: Option<u64>,
    trigger: Option<System1Trigger>,
    pub outcome: Outcome,
    pub elapsed: u64,
    baseline: Effort,
    previous: Effort,
    selected: Effort,
    pub effective: Effort,
    pub http: bool,
    pub fallback: bool,
}
impl serde::Serialize for Step {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let s = self;
        (
            s.timestamp,
            s.number,
            s.trigger,
            &s.outcome,
            s.elapsed,
            &s.baseline,
            &s.previous,
            &s.selected,
            &s.effective,
            s.http,
            s.fallback,
        )
            .serialize(serializer)
    }
}
type Job = Box<dyn FnOnce() + Send>;
static WRITES: Mutex<Option<VecDeque<Job>>> = Mutex::new(None);

#[derive(Default, Debug)]
pub(in crate::session) struct Recorder {
    rows: Vec<Step>,
    number: u64,
    model: String,
    started: Option<Instant>,
    fallback: bool,
    owner: Weak<Session>,
}
impl TurnContext {
    fn update_decision(&self, edit: impl FnOnce(&mut Step)) {
        if let Some(lock) = &self.recorder {
            let mut r = lock.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(start) = r.started
                && let Some(row) = r.rows.last_mut()
            {
                row.elapsed = start.elapsed().as_millis() as u64;
                edit(row);
            }
        }
    }
    pub(super) fn skip_decision<T>(&self, reason: &'static str) -> Option<T> {
        self.update_decision(|row| row.outcome = reason.into());
        None
    }
    pub(crate) fn mark_fallback(&self) {
        if let Some(lock) = &self.recorder {
            lock.lock().unwrap_or_else(PoisonError::into_inner).fallback = true;
        }
    }
    pub(super) fn record_failure(&self, error: System1Error) {
        self.update_decision(|row| row.outcome = failure(error));
    }
    pub(in crate::session) fn finish_decision(
        &self,
        api: &DecisionApiOutcome,
        disposition: DecisionDisposition,
        error: Option<System1Error>,
        selected: Effort,
        http: bool,
    ) {
        use DecisionApiOutcome::*;
        use DecisionDisposition::*;
        use System1Error::*;
        self.update_decision(|row| {
            row.selected = selected;
            row.http = http && !matches!(error, Some(Credentials | InvalidRequest));
            row.outcome = match (error, api, disposition) {
                (Some(System1Error::Timeout), Success, _) => "timeout_publication",
                (Some(System1Error::Timeout), _, _) if http => "timeout_api",
                (Some(e), _, _) => {
                    row.outcome = failure(e);
                    return;
                }
                (_, _, Applied) => "changed",
                (_, _, Selected) => "selected",
                (_, _, Unchanged) => "unchanged",
                (_, _, DecisionDisposition::Cancelled) => "cancelled",
                (_, _, Superseded) => "superseded",
                (_, _, DecisionDisposition::Rejected) => "rejected",
                (_, InvalidImage | ImagePreparationFailed, _) => "error_image",
                _ => "unavailable",
            }
            .into();
        });
    }
}
fn failure(error: System1Error) -> Outcome {
    use System1Error::*;
    match error {
        Http { status } => return format!("error_http_{status}").into(),
        Timeout => "timeout_preparation",
        Credentials => "error_credentials",
        InvalidRequest => "error_invalid_request",
        Transport | TransportDetails { .. } => "error_transport",
        InvalidResponse => "error_invalid_response",
        ResponseTooLarge => "error_response_too_large",
        Rejected => "error_rejected",
    }
    .into()
}
impl Session {
    pub(super) fn begin_decision(self: &Arc<Self>, turn: &TurnContext, trigger: System1Trigger) {
        if let Some(lock) = &turn.recorder {
            let settings = turn.next_step_settings.load();
            let mut r = lock.lock().unwrap_or_else(PoisonError::into_inner);
            self.start_row(turn, &mut r, &settings.model_info.slug, trigger);
        }
    }
    fn start_row(
        self: &Arc<Self>,
        t: &TurnContext,
        r: &mut Recorder,
        model: &str,
        trigger: System1Trigger,
    ) {
        if r.rows.len() == 16 || r.model != model {
            self.write_steps(t, r);
            model.clone_into(&mut r.model);
            r.owner = Arc::downgrade(self);
        }
        if r.rows.is_empty() {
            r.rows.reserve(16);
        }
        r.rows.push(Step {
            timestamp: Utc::now().timestamp_millis(),
            trigger: Some(trigger),
            outcome: "skip_unavailable".into(),
            ..Step::default()
        });
        r.started = Some(Instant::now());
        r.fallback = false;
    }
    pub(super) fn capture_system1_step(
        self: &Arc<Self>,
        step: &StepContext,
        effort: Option<&ReasoningEffort>,
    ) {
        use System1Trigger::*;
        let t = &step.turn;
        let Some(lock) = &t.recorder else { return };
        let mut r = lock.lock().unwrap_or_else(PoisonError::into_inner);
        let model = &step.settings.model_info;
        if r.started.is_none() || r.model != model.slug {
            let trigger = if r.number == 0 { TurnStart } else { ToolResult };
            self.start_row(t, &mut r, &model.slug, trigger);
            r.rows.last_mut().expect("started step").outcome = "skip_no_selection".into();
        }
        r.started = None;
        r.number += 1;
        let (n, fallback) = (r.number, r.fallback);
        let row = r.rows.last_mut().expect("started step");
        row.number = Some(n);
        let baseline = t.extension_data.get::<System1Baseline>();
        row.baseline = baseline
            .map_or_else(|| t.reasoning_effort().cloned(), |v| v.0.clone())
            .or_else(|| model.default_reasoning_level.clone());
        let prior = t.extension_data.get::<System1ModelStepStarted>();
        row.previous = prior.and_then(|v| v.0.clone());
        row.effective = effort.cloned();
        row.fallback = fallback && row.baseline == row.effective;
        if r.rows.len() == 16 {
            self.write_steps(t, &mut r);
        }
    }
    pub(in crate::session) fn flush_system1_steps(&self, t: &TurnContext) {
        if let Some(lock) = &t.recorder {
            let mut r = lock.lock().unwrap_or_else(PoisonError::into_inner);
            self.write_steps(t, &mut r);
        }
    }
    fn write_steps(&self, t: &TurnContext, r: &mut Recorder) {
        if r.rows.is_empty() {
            return;
        }
        r.started = None;
        let rows = std::mem::take(&mut r.rows);
        let count = rows.len() as u64;
        let (id, turn, model) = (self.thread_id(), t.sub_id.clone(), r.model.clone());
        let budget = t.config.system1.decision_timeout_ms;
        let home = t.config.codex_home.to_path_buf();
        let data = &self.services.thread_extension_data;
        let session = data.get::<System1Session>();
        let backend = session
            .as_ref()
            .and_then(|s| s.profile.get())
            .map(|p| p.settings.backend);
        let lost = data.get_or_init(Loss::default);
        let owner = r.owner.clone();
        let mut queue = WRITES.lock().unwrap_or_else(PoisonError::into_inner);
        if queue.as_ref().is_some_and(|q| q.len() >= 16) {
            return lost.report(owner, count);
        }
        let start = queue.is_none();
        let job = move || {
            let drops = lost.0.swap(/*val*/ 0, Ordering::Relaxed);
            let backend = match backend {
                Some(System1Backend::Openai) => "openai",
                Some(System1Backend::Typesafe) => "typesafe",
                None => "unresolved",
            };
            let record = (id, turn, model, backend, budget, drops, rows);
            if let Err(error) = append(&home, &record) {
                tracing::warn!(%error,"System1 decision recording failed");
                lost.report(owner, count + drops)
            }
        };
        queue.get_or_insert_default().push_back(Box::new(job));
        if start {
            tokio::task::spawn_blocking(|| {
                loop {
                    let mut q = WRITES.lock().unwrap_or_else(PoisonError::into_inner);
                    let Some(job) = q.as_mut().and_then(VecDeque::pop_front) else {
                        *q = None;
                        break;
                    };
                    drop(q);
                    job();
                }
            });
        }
    }
}
#[derive(Default)]
struct Loss(AtomicU64, AtomicBool);
impl Loss {
    fn report(&self, owner: Weak<Session>, count: u64) {
        self.0.fetch_add(count, Ordering::Relaxed);
        if !self.1.swap(/*val*/ true, Ordering::Relaxed) {
            tokio::spawn(async move {
                if let Some(s) = owner.upgrade() {
                    use codex_protocol::protocol::*;
                    let message =
                        "System1 decision recorder lost steps. Reports may be incomplete.".into();
                    let msg = EventMsg::Warning(WarningEvent { message });
                    s.deliver_event_raw(Event {
                        id: String::new(),
                        msg,
                    })
                    .await;
                }
            });
        }
    }
}
fn append(home: &std::path::Path, record: &impl serde::Serialize) -> std::io::Result<()> {
    let today = Utc::now().date_naive();
    let name = format!("v1-{today}.jsonl");
    let mut file =
        super::super::decision_log::open_private_log(home, /*thread_id*/ None, &name)?;
    let mut bytes = serde_json::to_vec(record)?;
    bytes.push(b'\n');
    let size = file.metadata()?.len() + bytes.len() as u64;
    let limit = 32 * 1024 * 1024;
    if size > limit {
        return Err(std::io::Error::other("daily limit reached"));
    }
    // The locked file grows during the day; older files only change on rotation.
    static BUDGET: Mutex<Option<(std::path::PathBuf, u64)>> = Mutex::new(None);
    let path = home.join(&name);
    let mut budget = BUDGET.lock().unwrap_or_else(PoisonError::into_inner);
    if !budget
        .as_ref()
        .is_some_and(|(file, cap)| file == &path && size <= *cap)
    {
        let mut cap = limit;
        for (day, file) in decision_files(home)?
            .into_iter()
            .rev()
            .filter(|(d, _)| *d < today)
        {
            let len = file.metadata()?.len();
            if len > cap - size || (today - day).num_days() >= 30 {
                std::fs::remove_file(file)?;
            } else {
                cap -= len;
            }
        }
        *budget = Some((path, cap));
    }
    file.write_all(&bytes)
}
pub fn decision_files(
    home: &std::path::Path,
) -> std::io::Result<Vec<(chrono::NaiveDate, std::path::PathBuf)>> {
    let dir = home.join("system1");
    let mut files = vec![];
    if dir.try_exists()? {
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if let Ok(date) = chrono::NaiveDate::parse_from_str(name, "v1-%Y-%m-%d.jsonl")
                && name == format!("v1-{date}.jsonl")
                && entry.file_type()?.is_file()
            {
                files.push((date, entry.path()));
            }
        }
        files.sort_unstable();
    }
    Ok(files)
}
