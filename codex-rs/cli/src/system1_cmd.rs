use chrono::Utc;
use codex_core::DecisionStep;
use codex_protocol::ThreadId;
use std::collections::BTreeMap;
use std::fs;
use std::io::BufRead;
use std::io::BufReader;
use std::io::Read;
use std::io::Write;

#[derive(Debug, clap::Subcommand)]
pub(crate) enum System1Command {
    /// Summarize local System1 decisions without making requests.
    Report {
        /// Look back this far (for example 30m, 24h or 7d).
        #[arg(long, default_value = "7d", value_parser = duration)]
        since: chrono::TimeDelta,
        /// Show this thread’s individual steps as well as totals.
        #[arg(long, value_name = "UUID", value_parser = ThreadId::from_string)]
        thread: Option<ThreadId>,
        #[arg(long, value_parser = ["model", "backend"])]
        group_by: Option<String>,
    },
}

fn duration(value: &str) -> Result<chrono::TimeDelta, &'static str> {
    let units = [
        ('s', 1),
        ('m', 60),
        ('h', 3600),
        ('d', 86400),
        ('w', 604800),
    ];
    units
        .into_iter()
        .find_map(|(unit, scale)| {
            let n = value.strip_suffix(unit)?.parse::<i64>().ok()?;
            chrono::TimeDelta::try_seconds(n.checked_mul(scale)?)
        })
        .filter(|d| d.num_seconds() > 0)
        .ok_or("expected a positive duration such as 30m, 24h or 7d")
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
    counts: BTreeMap<&'static str, u64>,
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
            .unwrap_or(chrono::DateTime::UNIX_EPOCH);
        let mut out = std::io::stdout().lock();
        writeln!(out, "System1 report since {cutoff}")?;
        if let Some(id) = thread {
            writeln!(out, "Thread {id}")?;
        }
        let mut summaries = BTreeMap::<String, Summary>::new();
        let (mut drops, mut malformed, mut errors) = (0u128, 0, 0);
        let home = codex_core::config::find_codex_home()?;
        for (_, path) in codex_core::decision_files(&home)? {
            let Ok(file) = fs::File::open(path).inspect_err(|_| errors += 1) else {
                continue;
            };
            let mut reader = BufReader::new(file);
            let mut line = Vec::new();
            loop {
                line.clear();
                let mut bounded = reader.by_ref().take(1024 * 1024);
                let Ok(1..) = bounded
                    .read_until(b'\n', &mut line)
                    .inspect_err(|_| errors += 1)
                else {
                    break;
                };
                if !line.ends_with(b"\n") {
                    malformed += 1;
                    if reader.skip_until(b'\n').is_err() {
                        errors += 1;
                        break;
                    }
                    continue;
                }
                let Ok((id, turn, model, backend, budget, lost, mut steps)) =
                    serde_json::from_slice::<Batch>(&line)
                else {
                    malformed += 1;
                    continue;
                };
                if thread.is_some_and(|t| t != id) {
                    continue;
                }
                drops += u128::from(lost);
                steps.retain(|s| s.timestamp >= cutoff.timestamp_millis());
                if steps.is_empty() {
                    continue;
                }
                if thread.is_some() {
                    writeln!(
                        out,
                        "  Turn {turn:?}: model={model:?} backend={backend:?} budget_ms={budget}"
                    )?;
                }
                let label = match group_by.as_deref() {
                    Some("model") => format!("Model {model:?}"),
                    Some("backend") => format!("Backend {backend:?}"),
                    _ => "Overall".into(),
                };
                let summary = summaries.entry(label).or_default();
                *summary.counts.entry("batches").or_default() += 1;
                for step in steps {
                    if thread.is_some() {
                        writeln!(out, "    {step:?}")?;
                    }
                    summary.record(step);
                }
            }
        }
        if summaries.is_empty() {
            writeln!(out, "No matching System1 records.")?;
        }
        for (label, s) in summaries {
            write!(out, "{label}:")?;
            for key in [
                "batches",
                "steps",
                "decisions",
                "skips",
                "timeouts",
                "errors",
                "fallbacks",
                "http_attempts",
                "unsampled",
            ] {
                write!(out, " {key}={}", s.counts.get(key).unwrap_or(&0))?;
            }
            writeln!(
                out,
                "\n  Outcomes: {:?}\n  Effective effort: {:?}",
                s.outcomes, s.efforts
            )?;
            for (p, name) in [(50, "p50"), (95, "p95"), (99, "p99"), (100, "max")] {
                let mut rank = (s.counts["http_attempts"] * p).div_ceil(100);
                for (ms, n) in &s.latency {
                    if rank <= *n {
                        writeln!(out, "  HTTP-attempted decision latency: {name}={ms} ms")?;
                        break;
                    }
                    rank -= n;
                }
            }
        }
        writeln!(
            out,
            "Scan gaps: unattributed dropped records={drops}; malformed, oversized or incomplete lines={malformed}; read errors={errors}"
        )?;
        Ok(())
    }
}

impl Summary {
    fn record(&mut self, step: DecisionStep) {
        let reason = step.outcome.into_owned();
        let kind = match reason.as_str() {
            "changed" | "unchanged" | "selected" => "decisions",
            s if s.starts_with("skip_") => "skips",
            s if s.starts_with("timeout_") => "timeouts",
            s if s.starts_with("error_") => "errors",
            _ => "other",
        };
        *self.counts.entry(kind).or_default() += 1;
        *self.outcomes.entry(reason).or_default() += 1;
        *self.counts.entry("fallbacks").or_default() += u64::from(step.fallback);
        *self.counts.entry("http_attempts").or_default() += u64::from(step.http);
        if step.http {
            *self.latency.entry(step.elapsed).or_default() += 1;
        }
        if step.number.is_some() {
            *self.counts.entry("steps").or_default() += 1;
            let effort = step
                .effective
                .map_or_else(|| "unspecified".into(), |e| e.to_string());
            *self.efforts.entry(effort).or_default() += 1;
        } else {
            *self.counts.entry("unsampled").or_default() += 1;
        }
    }
}
