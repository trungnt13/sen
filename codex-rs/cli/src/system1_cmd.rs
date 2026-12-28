use anyhow::Context;
use chrono::TimeDelta;
use chrono::Utc;
use codex_core::DecisionStep;
use codex_protocol::ThreadId;
use codex_protocol::openai_models::ReasoningEffort;
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::io::BufRead;
use std::io::BufReader;
use std::io::Read;
use std::io::Write;
use std::path::Path;

const MAX_FILE_BYTES: u64 = 32 * 1024 * 1024;
const MAX_LINE_BYTES: u64 = 1024 * 1024;

#[derive(Debug, clap::Subcommand)]
pub(crate) enum System1Command {
    /// Summarize local System1 decisions without making requests.
    Report {
        /// Look back this far (for example 30m, 24h or 7d).
        #[arg(long, default_value = "7d", value_parser = duration)]
        since: TimeDelta,
        /// Show this thread's individual steps as well as totals.
        #[arg(long, value_name = "UUID", value_parser = ThreadId::from_string)]
        thread: Option<ThreadId>,
        /// Group totals by model or decision backend.
        #[arg(long, value_parser = ["model", "backend"])]
        group_by: Option<String>,
    },
}

type Batch = (
    ThreadId,
    String,
    String,
    String,
    u64,
    u64,
    Vec<DecisionStep>,
);

#[derive(Default)]
struct Summary {
    batches: u64,
    fallbacks: u64,
    unsampled: u64,
    outcomes: BTreeMap<String, u64>,
    efforts: BTreeMap<String, u64>,
    latency: BTreeMap<u64, u64>,
}

impl System1Command {
    pub(crate) fn run(self) -> anyhow::Result<()> {
        let Self::Report {
            since,
            thread,
            group_by,
        } = self;
        let cutoff = Utc::now()
            .checked_sub_signed(since)
            .unwrap_or(chrono::DateTime::UNIX_EPOCH)
            .max(chrono::DateTime::UNIX_EPOCH);
        let home = codex_core::config::find_codex_home()?;
        let files = codex_core::decision_files(home.as_path())
            .context("could not scan System1 decisions")?;
        let mut out = io::stdout().lock();
        writeln!(out, "System1 report since {cutoff}")?;
        if let Some(id) = thread {
            writeln!(out, "Thread {id}")?;
        }
        let mut summaries = BTreeMap::<String, Summary>::new();
        let (mut drops, mut malformed, mut read_errors) = (0u128, 0, 0);
        let mut line = Vec::new();
        for (_, path) in files
            .into_iter()
            .filter(|(day, _)| *day >= cutoff.date_naive())
        {
            let Ok(file) = open_recording(&path).inspect_err(|_| read_errors += 1) else {
                continue;
            };
            let mut reader = BufReader::new(file).take(MAX_FILE_BYTES);
            loop {
                line.clear();
                let Ok(1..) = reader
                    .by_ref()
                    .take(MAX_LINE_BYTES)
                    .read_until(b'\n', &mut line)
                    .inspect_err(|_| read_errors += 1)
                else {
                    break;
                };
                if !line.ends_with(b"\n") {
                    malformed += 1;
                    if reader.skip_until(b'\n').is_err() {
                        read_errors += 1;
                        break;
                    }
                    continue;
                }
                let Ok((id, turn, model, backend, budget_ms, lost, mut steps)) =
                    serde_json::from_slice::<Batch>(&line)
                else {
                    malformed += 1;
                    continue;
                };
                if thread.is_some_and(|thread| thread != id) {
                    continue;
                }
                steps.retain(|step| step.0 >= cutoff.timestamp_millis());
                if steps.is_empty() {
                    continue;
                }
                // Drops are carried by a batch; their individual timestamps are unknown.
                drops += u128::from(lost);
                if thread.is_some() {
                    writeln!(
                        out,
                        "  Turn {turn:?}: model={model:?} backend={backend:?} budget_ms={budget_ms}"
                    )?;
                }
                let label = match group_by.as_deref() {
                    Some("model") => format!("Model {model:?}"),
                    Some("backend") => format!("Backend {backend:?}"),
                    _ => "Overall".into(),
                };
                let summary = summaries.entry(label).or_default();
                summary.batches += 1;
                for step in steps {
                    summary.record(step, thread.map(|_| &mut out))?;
                }
            }
        }
        if summaries.is_empty() {
            writeln!(out, "No matching System1 records.")?;
        }
        for (label, summary) in summaries {
            summary.write(&mut out, &label)?;
        }
        writeln!(
            out,
            "Scan gaps (scanned files): unattributed dropped records={drops}; malformed, oversized or incomplete lines={malformed}; read errors={read_errors}"
        )?;
        Ok(())
    }
}

fn duration(value: &str) -> Result<TimeDelta, &'static str> {
    [
        ('s', 1),
        ('m', 60),
        ('h', 3600),
        ('d', 86400),
        ('w', 604800),
    ]
    .into_iter()
    .find_map(|(unit, scale)| {
        let count = value.strip_suffix(unit)?.parse::<i64>().ok()?;
        TimeDelta::try_seconds(count.checked_mul(scale)?)
    })
    .filter(|duration| duration.num_seconds() > 0)
    .ok_or("expected a positive duration such as 30m, 24h or 7d")
}

fn open_recording(path: &Path) -> io::Result<fs::File> {
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(io::Error::other("not a regular System1 decision file"));
    }
    let mut options = fs::File::options();
    options.read(/*read*/ true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() > MAX_FILE_BYTES {
        return Err(io::Error::other(
            "invalid System1 decision file type or size",
        ));
    }
    Ok(file)
}

impl Summary {
    fn record(
        &mut self,
        step: DecisionStep,
        detail: Option<&mut impl Write>,
    ) -> anyhow::Result<()> {
        let DecisionStep(
            at_ms,
            number,
            trigger,
            outcome,
            elapsed_ms,
            base,
            prev,
            selected,
            effective,
            http,
            fallback,
        ) = step;
        let effort = |level: &Option<ReasoningEffort>| {
            level
                .as_ref()
                .map_or_else(|| "unspecified".into(), ToString::to_string)
        };
        if let Some(out) = detail {
            let n = number.map_or_else(|| "unsampled".into(), |n| n.to_string());
            let trigger = serde_json::to_string(&trigger)?;
            let [baseline, previous, selected, effective] =
                [&base, &prev, &selected, &effective].map(effort);
            writeln!(
                out,
                "    at_ms={at_ms} step={n} trigger={trigger} outcome={outcome:?} elapsed_ms={elapsed_ms} baseline={baseline:?} previous={previous:?} selected={selected:?} effective={effective:?} http_attempted={http} fallback={fallback}"
            )?;
        }
        *self.outcomes.entry(outcome).or_default() += 1;
        self.fallbacks += u64::from(fallback);
        if http {
            *self.latency.entry(elapsed_ms).or_default() += 1;
        }
        if number.is_some() {
            *self.efforts.entry(effort(&effective)).or_default() += 1;
        } else {
            self.unsampled += 1;
        }
        Ok(())
    }

    fn write(&self, out: &mut impl Write, label: &str) -> io::Result<()> {
        let Self {
            batches,
            fallbacks,
            unsampled,
            outcomes,
            efforts,
            latency,
        } = self;
        let steps: u64 = efforts.values().sum();
        let http_attempts: u64 = latency.values().sum();
        let (mut decisions, mut skips, mut timeouts, mut errors) = (0, 0, 0, 0);
        for (reason, count) in outcomes {
            match reason.as_str() {
                "changed" | "unchanged" | "selected" => decisions += count,
                reason if reason.starts_with("skip_") => skips += count,
                reason if reason.starts_with("timeout_") => timeouts += count,
                reason if reason.starts_with("error_") => errors += count,
                _ => {}
            }
        }
        writeln!(
            out,
            "{label}: batches={batches} steps={steps} decisions={decisions} skips={skips} timeouts={timeouts} errors={errors} fallbacks={fallbacks} http_attempts={http_attempts} unsampled={unsampled}"
        )?;
        if !latency.is_empty() {
            write!(out, "  HTTP-attempted latency (ms):")?;
            for (p, name) in [(50, "p50"), (95, "p95"), (99, "p99"), (100, "max")] {
                let mut rank = (http_attempts * p).div_ceil(/*rhs*/ 100);
                for (ms, count) in latency {
                    if rank <= *count {
                        write!(out, " {name}={ms}")?;
                        break;
                    }
                    rank -= count;
                }
            }
            writeln!(out)?;
        }
        writeln!(
            out,
            "  Effective effort: {efforts:?}\n  Outcomes: {outcomes:?}"
        )
    }
}
