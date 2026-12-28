use super::super::decision_log::DecisionApiOutcome;
use super::super::decision_log::DecisionDisposition;
use super::super::decision_log::open_private_log;
use super::super::session::Session;
use super::super::step_context::StepContext;
use super::super::turn_context::TurnContext;
use super::System1Baseline;
use super::System1ModelStepStarted;
use super::System1Session;
use chrono::Utc;
use codex_config::System1Trigger;
use codex_protocol::openai_models::ReasoningEffort;
use codex_protocol::protocol::System1Error;
use std::borrow::Cow;
use std::collections::VecDeque;
use std::io;
use std::io::Write;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::PoisonError;
use std::sync::Weak;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use tokio::time::Instant;

const BATCH: usize = 16;
// One drain per process. None means no job is scheduled, even across CLI runtimes.
type WriteJob = Box<dyn FnOnce() + Send>;
static WRITES: Mutex<Option<VecDeque<WriteJob>>> = Mutex::new(None);

#[derive(Default)]
struct Lost {
    steps: AtomicU64,
    reported: AtomicBool,
}

impl Lost {
    fn record(&self, count: u64, session: Weak<Session>) {
        self.steps.fetch_add(count, Ordering::Relaxed);
        if !self.reported.swap(/*val*/ true, Ordering::Relaxed) {
            tokio::spawn(async move {
                use codex_protocol::protocol::Event;
                use codex_protocol::protocol::EventMsg;
                use codex_protocol::protocol::WarningEvent;
                if let Some(session) = session.upgrade() {
                    session.deliver_event_raw(Event {
                        id: String::new(),
                        msg: EventMsg::Warning(WarningEvent {
                            message: "System1 compact recording lost steps. Reports may be incomplete.".into(),
                        }),
                    }).await;
                }
            });
        }
    }
}

#[derive(Default)]
struct Recorder {
    session: Weak<Session>,
    number: u64,
    pending: Option<Decision>,
    steps: Vec<Step>,
    model: String,
}

struct Decision {
    at_ms: i64,
    started: Instant,
    trigger: System1Trigger,
    outcome: Cow<'static, str>,
    elapsed: u64,
    selected: Option<ReasoningEffort>,
    http: bool,
    fallback: bool,
}

type Step = (
    i64,
    Option<u64>,
    System1Trigger,
    Cow<'static, str>,
    u64,
    Option<ReasoningEffort>,
    Option<ReasoningEffort>,
    Option<ReasoningEffort>,
    Option<ReasoningEffort>,
    bool,
    bool,
);

impl Recorder {
    // A steer or cancellation can replace an already completed decision before sampling.
    // Keep its outcome but do not count it as a model step or infer an effective effort.
    fn keep_unsampled(&mut self) {
        if let Some(d) = self.pending.take() {
            self.steps.push((
                d.at_ms, None, d.trigger, d.outcome, d.elapsed, None, None, d.selected, None,
                d.http, false,
            ));
        }
    }
}

impl Session {
    pub(super) fn begin_decision(self: &Arc<Self>, turn: &TurnContext, trigger: System1Trigger) {
        if !turn.config.system1.compact || turn.config.ephemeral {
            return;
        }
        let recorder = turn.extension_data.get_or_init(Mutex::<Recorder>::default);
        let mut r = recorder.lock().unwrap_or_else(PoisonError::into_inner);
        r.keep_unsampled();
        let settings = turn.next_step_settings.load();
        if r.steps.len() >= BATCH || r.model != settings.model_info.slug {
            self.write_steps(turn, &mut r);
            r.model.clone_from(&settings.model_info.slug);
        }
        r.session = Arc::downgrade(self);
        r.pending = Some(Decision {
            at_ms: Utc::now().timestamp_millis(),
            started: Instant::now(),
            trigger,
            outcome: "skip_unavailable".into(),
            elapsed: 0,
            selected: None,
            http: false,
            fallback: false,
        });
    }
}

impl TurnContext {
    pub(super) fn skip_decision(&self, reason: &'static str) -> Option<ReasoningEffort> {
        if self.config.system1.compact
            && let Some(recorder) = self.extension_data.get::<Mutex<Recorder>>()
            && let Some(d) = &mut recorder
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .pending
        {
            d.outcome = reason.into();
            d.elapsed = d.started.elapsed().as_millis() as u64;
        }
        None
    }

    pub(crate) fn mark_fallback(&self) {
        if self.config.system1.compact
            && let Some(recorder) = self.extension_data.get::<Mutex<Recorder>>()
            && let Some(d) = &mut recorder
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .pending
        {
            d.fallback = true;
        }
    }

    pub(in crate::session) fn finish_decision(
        &self,
        api: &DecisionApiOutcome,
        disposition: DecisionDisposition,
        error: Option<System1Error>,
        selected: Option<ReasoningEffort>,
        http: bool,
    ) {
        if !self.config.system1.compact {
            return;
        }
        let Some(recorder) = self.extension_data.get::<Mutex<Recorder>>() else {
            return;
        };
        let mut recorder = recorder.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(d) = &mut recorder.pending else {
            return;
        };
        d.elapsed = d.started.elapsed().as_millis() as u64;
        d.selected = selected;
        d.http = http
            && !matches!(
                error,
                Some(System1Error::Credentials | System1Error::InvalidRequest)
            );
        d.outcome = match error {
            Some(System1Error::Timeout) if matches!(api, DecisionApiOutcome::Success) => {
                "timeout_publication"
            }
            Some(System1Error::Timeout) if http => "timeout_api",
            Some(System1Error::Timeout) => "timeout_preparation",
            Some(System1Error::Http { status }) => {
                d.outcome = format!("error_http_{status}").into();
                return;
            }
            Some(System1Error::Transport | System1Error::TransportDetails { .. }) => {
                "error_transport"
            }
            Some(System1Error::InvalidResponse) => "error_invalid_response",
            Some(System1Error::InvalidRequest) => "error_invalid_request",
            Some(System1Error::ResponseTooLarge) => "error_response_too_large",
            Some(System1Error::Credentials) => "error_credentials",
            Some(System1Error::Rejected) => "error_rejected",
            None => match disposition {
                DecisionDisposition::Applied => "changed",
                DecisionDisposition::Selected => "selected",
                DecisionDisposition::Unchanged => "unchanged",
                DecisionDisposition::Rejected => "rejected",
                DecisionDisposition::Cancelled => "cancelled",
                DecisionDisposition::Superseded => "superseded",
                DecisionDisposition::TargetUnavailable => match api {
                    DecisionApiOutcome::InvalidImage
                    | DecisionApiOutcome::ImagePreparationFailed => "error_image",
                    _ => "unavailable",
                },
                DecisionDisposition::Warmup => return,
            },
        }
        .into();
    }
}

impl Session {
    pub(crate) fn capture_system1_step(
        self: &Arc<Self>,
        step: &StepContext,
        effort: Option<&ReasoningEffort>,
    ) {
        let turn = &step.turn;
        if !turn.config.system1.compact || turn.config.ephemeral {
            return;
        }
        let recorder = turn.extension_data.get_or_init(Mutex::<Recorder>::default);
        let mut r = recorder.lock().unwrap_or_else(PoisonError::into_inner);
        if r.number == 0 {
            r.session = Arc::downgrade(self);
        }
        r.number += 1;
        let number = r.number;
        let model = &step.settings.model_info;
        if r.model != model.slug {
            r.keep_unsampled();
            self.write_steps(turn, &mut r);
            r.model.clone_from(&model.slug);
        }
        let d = r.pending.take().unwrap_or_else(|| Decision {
            at_ms: Utc::now().timestamp_millis(),
            started: Instant::now(),
            trigger: if number == 1 {
                System1Trigger::TurnStart
            } else {
                System1Trigger::ToolResult
            },
            outcome: "skip_no_selection".into(),
            elapsed: 0,
            selected: None,
            http: false,
            fallback: false,
        });
        let baseline = turn
            .extension_data
            .get::<System1Baseline>()
            .map_or_else(|| turn.reasoning_effort().cloned(), |v| v.0.clone())
            .or_else(|| model.default_reasoning_level.clone());
        let previous = turn
            .extension_data
            .get::<System1ModelStepStarted>()
            .and_then(|v| v.0.clone());
        r.steps.push((
            d.at_ms,
            Some(number),
            d.trigger,
            d.outcome,
            d.elapsed,
            baseline.clone(),
            previous,
            d.selected,
            effort.cloned(),
            d.http,
            d.fallback && effort == baseline.as_ref(),
        ));
        if r.steps.len() >= BATCH {
            self.write_steps(turn, &mut r);
        }
    }

    pub(in crate::session) fn flush_system1_steps(&self, turn: &TurnContext) {
        if turn.config.system1.compact
            && let Some(r) = turn.extension_data.get::<Mutex<Recorder>>()
        {
            let mut r = r.lock().unwrap_or_else(PoisonError::into_inner);
            r.keep_unsampled();
            self.write_steps(turn, &mut r);
        }
    }

    fn write_steps(&self, turn: &TurnContext, r: &mut Recorder) {
        if r.steps.is_empty() {
            return;
        }
        let lost = self
            .services
            .thread_extension_data
            .get_or_init(Lost::default);
        let steps = std::mem::take(&mut r.steps);
        let count = steps.len() as u64;
        let session = r.session.clone();
        let mut queue = WRITES.lock().unwrap_or_else(PoisonError::into_inner);
        if queue.as_ref().is_some_and(|q| q.len() >= 16) {
            lost.record(count, session);
            return;
        }
        let home = turn.config.codex_home.to_path_buf();
        let thread = self.thread_id();
        let id = turn.sub_id.clone();
        let model = r.model.clone();
        let budget = turn.config.system1.decision_timeout_ms;
        let backend = self
            .services
            .thread_extension_data
            .get::<System1Session>()
            .and_then(|s| {
                s.profile.get().map(|p| match p.settings.backend {
                    codex_config::System1Backend::Openai => "openai",
                    codex_config::System1Backend::Typesafe => "typesafe",
                })
            })
            .unwrap_or("unresolved");
        let start = queue.is_none();
        queue
            .get_or_insert_with(VecDeque::new)
            .push_back(Box::new(move || {
                let dropped = lost.steps.swap(/*val*/ 0, Ordering::Relaxed);
                let record = (thread, id, model, backend, budget, dropped, steps);
                if let Err(error) = append(&home, &record) {
                    lost.record(count + dropped, session);
                    tracing::warn!(%error,"System1 compact recording failed");
                }
            }));
        if start {
            tokio::task::spawn_blocking(|| {
                loop {
                    let job = {
                        let mut queue = WRITES.lock().unwrap_or_else(PoisonError::into_inner);
                        let Some(job) = queue.as_mut().and_then(VecDeque::pop_front) else {
                            *queue = None;
                            return;
                        };
                        job
                    };
                    job();
                }
            });
        }
    }
}

fn append(home: &Path, record: &impl serde::Serialize) -> io::Result<()> {
    let today = Utc::now().date_naive();
    let name = format!("v1-{today}.jsonl");
    let mut file = open_private_log(home, /*thread_id*/ None, &name)?;
    let mut bytes = serde_json::to_vec(record)?;
    bytes.push(b'\n');
    const LIMIT: u64 = 32 * 1024 * 1024;
    let size = file.metadata()?.len() + bytes.len() as u64;
    if size > LIMIT {
        return Err(io::Error::other("daily System1 limit reached"));
    }
    // Older days cannot grow. Recheck on rollover, switching homes, or crossing the
    // remaining budget. The file lock serializes this with other backend processes.
    static BUDGET: Mutex<Option<(PathBuf, u64)>> = Mutex::new(None);
    let path = home.join(&name);
    let mut budget = BUDGET.lock().unwrap_or_else(PoisonError::into_inner);
    if budget
        .as_ref()
        .is_some_and(|(last, remaining)| last == &path && size <= *remaining)
    {
        return file.write_all(&bytes);
    }
    let mut older = Vec::new();
    for entry in std::fs::read_dir(home.join("system1"))? {
        let entry = entry?;
        let filename = entry.file_name();
        let Some(date) = filename
            .to_str()
            .and_then(|s| s.strip_prefix("v1-"))
            .and_then(|s| s.strip_suffix(".jsonl"))
            .and_then(|s| s.parse::<chrono::NaiveDate>().ok())
        else {
            continue;
        };
        if date < today
            && filename == format!("v1-{date}.jsonl").as_str()
            && entry.file_type()?.is_file()
        {
            older.push((date, entry));
        }
    }
    older.sort_by_key(|(date, _)| std::cmp::Reverse(*date));
    let mut remaining = LIMIT;
    for (date, entry) in older {
        let len = entry.metadata()?.len();
        if len > remaining - size || (today - date).num_days() >= 30 {
            std::fs::remove_file(entry.path())?;
        } else {
            remaining -= len;
        }
    }
    *budget = Some((path, remaining));
    file.write_all(&bytes)
}
