use anyhow::Context;
use chrono::Utc;
use codex_core::DecisionStep as Row;
use codex_protocol::ThreadId;
use std::collections::BTreeMap;
use std::io::*;
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
#[derive(Debug, clap::Subcommand)]
pub(crate) enum System1Command {
    /// Summarize local System1 decisions without making requests.
    Report {
        #[arg(long, default_value = "7d")]
        since: String,
        #[arg(long, value_parser = ThreadId::from_string)]
        thread: Option<ThreadId>,
        #[arg(long, value_parser = ["model", "backend"])]
        group_by: Option<String>,
    },
}
type Batch = (ThreadId, String, String, String, u64, u64, Vec<Row>);
#[derive(Default)]
struct Summary {
    counts: BTreeMap<&'static str, u64>,
    outcomes: BTreeMap<String, u64>,
    efforts: BTreeMap<String, u64>,
    latency: Vec<u64>,
}
impl System1Command {
    pub(crate) fn run(self) -> anyhow::Result<()> {
        let Self::Report {
            mut since,
            thread,
            group_by,
        } = self;
        let unit = since.pop().context("expected 30m, 24h or 7d")?;
        let k = "smhdw".find(unit).context("expected s/m/h/d/w")?;
        let n = i64::try_from(since.parse::<std::num::NonZeroU64>()?.get())?;
        let ms = n.saturating_mul([1000, 60000, 3600000, 86400000, 604800000][k]);
        let cut = Utc::now().timestamp_millis().saturating_sub(ms).max(0);
        let since = chrono::DateTime::from_timestamp_millis(cut).unwrap_or_default();
        let mut out = stdout().lock();
        writeln!(out, "System1 report since {since}")?;
        let category = |why: &str| match why {
            "changed" | "unchanged" | "selected" => "decisions",
            w if w.starts_with("skip_") => "skips",
            w if w.starts_with("timeout_") => "timeouts",
            w if w.starts_with("error_") => "errors",
            _ => "other",
        };
        let mut groups = BTreeMap::<String, Summary>::new();
        let (mut lost, mut bad, mut errors) = (0u128, 0, 0);
        let home = codex_core::config::find_codex_home()?;
        let files = codex_core::decision_files(&home).context("cannot scan System1")?;
        for (_, path) in files.into_iter().filter(|(d, _)| *d >= since.date_naive()) {
            let mut opts = std::fs::File::options();
            #[cfg(unix)]
            opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
            let valid = |m: std::fs::Metadata| m.is_file() && m.len() <= 32 << 20;
            if !path.symlink_metadata().is_ok_and(valid) {
                errors += 1;
                continue;
            }
            opts.read(/*read*/ true);
            let file = opts.open(path).inspect_err(|_| errors += 1);
            let Ok(file) = file else { continue };
            let (mut reader, mut line) = (BufReader::new(file).take(32 << 20), Vec::new());
            loop {
                line.clear();
                let read = reader.read_until(b'\n', &mut line);
                let read = read.inspect_err(|_| errors += 1);
                let Ok(1..) = read else { break };
                let valid = |r: &Row| {
                    r.1 != Some(0)
                        && (category(&r.3) != "decisions" || (r.9 && r.7.is_some()))
                        && (category(&r.3) != "skips" || (!r.9 && r.7.is_none()))
                        && (!r.10 || r.5 == r.8)
                        && (r.1.is_some() || (!r.10 && r.8.is_none()))
                };
                let complete = line.len() <= 1 << 20 && line.ends_with(b"\n");
                let parse = || serde_json::from_slice::<Batch>(&line).ok();
                let parsed = complete.then(parse).flatten();
                let Some(batch) = parsed.filter(|b| b.6.iter().all(valid)) else {
                    bad += 1;
                    continue;
                };
                let (id, turn, model, backend, budget, drops, mut rows) = batch;
                rows.retain(|r| r.0 >= cut);
                if rows.is_empty() || thread.is_some_and(|t| t != id) {
                    continue;
                }
                lost += u128::from(drops);
                if thread.is_some() {
                    writeln!(out, "Thread {id} turn={turn:?} budget_ms={budget}")?;
                    writeln!(out, "model={model:?} backend={backend:?}")?;
                }
                let label = match group_by.as_deref() {
                    Some("model") => format!("Model {model:?}"),
                    Some("backend") => format!("Backend {backend:?}"),
                    _ => "Overall".into(),
                };
                let s = groups.entry(label).or_default();
                *s.counts.entry("batches").or_default() += 1;
                for (at, n, trigger, why, ms, base, prev, sel, eff, http, fallback) in rows {
                    let [base, prev, sel, effective] = [base, prev, sel, eff]
                        .map(|v| v.map_or_else(|| "unspecified".into(), |v| v.to_string()));
                    if thread.is_some() {
                        let step = n.map_or_else(|| "unsampled".into(), |v| v.to_string());
                        let trigger = serde_json::to_string(&trigger)?;
                        writeln!(
                            out,
                            "at_ms={at} step={step} trigger={trigger} outcome={why:?} elapsed_ms={ms} baseline={base:?} previous={prev:?} selected={sel:?} effective={effective:?} http_attempted={http} fallback={fallback}"
                        )?;
                    }
                    *s.counts.entry(category(&why)).or_default() += 1;
                    *s.outcomes.entry(why).or_default() += 1;
                    *s.counts.entry("fallbacks").or_default() += u64::from(fallback);
                    s.latency.extend(http.then_some(ms));
                    if n.is_some() {
                        *s.efforts.entry(effective).or_default() += 1;
                    }
                    let key = if n.is_some() { "steps" } else { "unsampled" };
                    *s.counts.entry(key).or_default() += 1;
                }
            }
        }
        if groups.is_empty() {
            writeln!(out, "No matching System1 records.")?;
        }
        for (label, mut s) in groups {
            s.counts.insert("http_attempts", s.latency.len() as u64);
            write!(out, "{label}:")?;
            let keys =
                "batches steps decisions skips timeouts errors fallbacks http_attempts unsampled";
            for k in keys.split_whitespace() {
                write!(out, " {k}={}", s.counts.get(k).unwrap_or(&0))?;
            }
            writeln!(out, "\nEffective effort: {:?}", s.efforts)?;
            writeln!(out, "Outcomes: {:?}", s.outcomes)?;
            let times = &mut s.latency;
            times.sort_unstable();
            if let Some(max) = times.last() {
                let at = |p: usize| times[(times.len() * p).div_ceil(100) - 1];
                let [p50, p95, p99] = [50, 95, 99].map(at);
                write!(out, "HTTP-attempted latency (ms): ")?;
                writeln!(out, "p50={p50} p95={p95} p99={p99} max={max}")?;
            }
        }
        write!(out, "Scan gaps: unattributed dropped records={lost}; ")?;
        writeln!(out, "bad lines={bad}; read errors={errors}")?;
        Ok(())
    }
}
