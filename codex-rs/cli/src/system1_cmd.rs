use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::io::BufRead;
use std::io::BufReader;
use std::io::Read;
use std::io::Write;

use anyhow::Context;
use chrono::DateTime;
use chrono::TimeDelta;
use chrono::Utc;
use clap::Parser;
use clap::Subcommand;
use clap::ValueEnum;
use codex_core::config::find_codex_home;
use codex_protocol::ThreadId;
use serde::Deserialize;

const MAX_LINE_BYTES: u64 = 1024 * 1024;

#[derive(Debug, Parser)]
pub(crate) struct System1Command {
    #[command(subcommand)]
    command: System1Subcommand,
}

#[derive(Debug, Subcommand)]
enum System1Subcommand {
    /// Summarize the local System1 recorder without loading configuration or making requests.
    Report(ReportCommand),
}

#[derive(Debug, Parser)]
struct ReportCommand {
    /// Look back this far (for example 30m, 24h, or 7d).
    #[arg(long, default_value = "7d", value_parser = parse_window)]
    since: TimeDelta,

    /// Filter by thread UUID and display its recorded steps.
    #[arg(long, value_name = "UUID", value_parser = ThreadId::from_string)]
    thread: Option<ThreadId>,

    /// Partition the summary by model or Decisions backend.
    #[arg(long, value_enum)]
    group_by: Option<GroupBy>,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum GroupBy {
    Model,
    Backend,
}

#[derive(Deserialize)]
struct TurnRecord(ThreadId, String, String, String, u64, u64, Vec<StepRecord>);

#[derive(Deserialize)]
struct StepRecord(
    i64,
    Option<u64>,
    String,
    String,
    u64,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    bool,
    bool,
);

#[derive(Default)]
struct Summary {
    batches: u64,
    steps: u64,
    decisions: u64,
    skips: u64,
    timeouts: u64,
    errors: u64,
    outcomes: BTreeMap<String, u64>,
    fallbacks: u64,
    attempts: u64,
    latency_ms: BTreeMap<u64, u64>,
    efforts: BTreeMap<String, u64>,
    max_elapsed_ms: u64,
    unsampled: u64,
}

impl System1Command {
    pub(crate) fn run(self) -> anyhow::Result<()> {
        match self.command {
            System1Subcommand::Report(report) => report.run(&mut io::stdout().lock()),
        }
    }
}

impl ReportCommand {
    fn run(self, out: &mut impl Write) -> anyhow::Result<()> {
        let directory = find_codex_home()?.join("system1");
        let entries = match fs::read_dir(&directory) {
            Ok(entries) => Some(entries),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(error).with_context(|| format!("read {directory:?}")),
        };
        let cutoff = Utc::now()
            .checked_sub_signed(self.since)
            .unwrap_or(DateTime::UNIX_EPOCH);
        let cutoff_ms = cutoff.timestamp_millis();
        writeln!(out, "System1 report since {}", cutoff.to_rfc3339())?;
        if let Some(thread) = self.thread {
            writeln!(out, "Thread {thread}")?;
        }

        let mut summaries = BTreeMap::<String, Summary>::new();
        let mut carried_drops = 0u128;
        let mut malformed_lines = 0;
        let mut read_errors = 0;
        let mut line = Vec::new();
        let mut files = Vec::new();
        for entry in entries.into_iter().flatten() {
            let Ok(entry) = entry else {
                read_errors += 1;
                continue;
            };
            let name = entry.file_name();
            if !name.to_str().is_some_and(|s| {
                chrono::NaiveDate::parse_from_str(s, "v1-%Y-%m-%d.jsonl")
                    .is_ok_and(|d| s == format!("v1-{d}.jsonl"))
            }) {
                continue;
            }
            let Ok(file_type) = entry.file_type() else {
                read_errors += 1;
                continue;
            };
            if !file_type.is_file() {
                continue;
            }
            files.push(entry.path());
        }
        files.sort();
        for path in files {
            let Ok(file) = fs::File::open(&path) else {
                read_errors += 1;
                continue;
            };
            let mut reader = BufReader::new(file);
            loop {
                line.clear();
                match reader
                    .by_ref()
                    .take(MAX_LINE_BYTES)
                    .read_until(b'\n', &mut line)
                {
                    Ok(0) => break,
                    Ok(_) => {}
                    Err(_) => {
                        read_errors += 1;
                        break;
                    }
                }
                if !line.ends_with(b"\n") {
                    // Skip an oversized line without allocating for the rest of it.
                    malformed_lines += 1;
                    if reader.skip_until(b'\n').is_err() {
                        read_errors += 1;
                        break;
                    }
                    continue;
                }
                let Ok(TurnRecord(thread, turn, model, backend, budget_ms, drops, steps)) =
                    serde_json::from_slice(&line)
                else {
                    malformed_lines += 1;
                    continue;
                };
                if self.thread.is_some_and(|filter| filter != thread) {
                    continue;
                }
                carried_drops += u128::from(drops);
                let mut steps = steps
                    .into_iter()
                    .filter(|step| step.0 >= cutoff_ms)
                    .peekable();
                if steps.peek().is_none() {
                    continue;
                }

                if self.thread.is_some() {
                    writeln!(
                        out,
                        "  Turn {turn:?} batch: model={model:?} backend={backend:?} budget_ms={budget_ms}"
                    )?;
                }
                let group = match self.group_by {
                    None => "Overall".to_string(),
                    Some(GroupBy::Model) => format!("Model {model:?}"),
                    Some(GroupBy::Backend) => format!("Backend {backend:?}"),
                };
                let summary = summaries.entry(group).or_default();
                summary.batches += 1;

                for StepRecord(
                    at_ms,
                    step,
                    trigger,
                    outcome,
                    elapsed_ms,
                    baseline,
                    previous,
                    selected,
                    effective,
                    http_attempted,
                    fallback,
                ) in steps
                {
                    if self.thread.is_some() {
                        let step = step.map_or_else(|| "unsampled".to_string(), |v| v.to_string());
                        let baseline = baseline.as_deref().unwrap_or("-");
                        let previous = previous.as_deref().unwrap_or("-");
                        let selected = selected.as_deref().unwrap_or("-");
                        let effective = effective.as_deref().unwrap_or("-");
                        writeln!(
                            out,
                            "    step={step} at_ms={at_ms} trigger={trigger:?} outcome={outcome:?} elapsed_ms={elapsed_ms} http_attempted={http_attempted} fallback={fallback} baseline={baseline:?} previous={previous:?} selected={selected:?} effective={effective:?}"
                        )?;
                    }
                    if step.is_some() {
                        summary.steps += 1;
                        *summary
                            .efforts
                            .entry(effective.unwrap_or_else(|| "unspecified".into()))
                            .or_default() += 1;
                    } else {
                        summary.unsampled += 1;
                    }
                    summary.record(outcome, elapsed_ms, http_attempted, fallback);
                }
            }
        }

        if summaries.is_empty() {
            writeln!(out, "No matching System1 records.")?;
        }
        for (group, summary) in summaries {
            writeln!(
                out,
                "{group}: batches={} steps={} decisions={} skips={} timeouts={} errors={} fallbacks={} http_attempts={} unsampled={}",
                summary.batches,
                summary.steps,
                summary.decisions,
                summary.skips,
                summary.timeouts,
                summary.errors,
                summary.fallbacks,
                summary.attempts,
                summary.unsampled
            )?;
            if summary.attempts > 0 {
                let percentile = |p: u64| {
                    let mut rank = (summary.attempts * p).div_ceil(100);
                    for (&ms, &count) in &summary.latency_ms {
                        if rank <= count {
                            return ms;
                        }
                        rank -= count;
                    }
                    summary.max_elapsed_ms
                };
                writeln!(
                    out,
                    "  Decision latency with HTTP attempt (ms): p50={} p90={} p99={} max={}",
                    percentile(50),
                    percentile(90),
                    percentile(99),
                    summary.max_elapsed_ms
                )?;
            }
            writeln!(out, "  Effective effort: {:?}", summary.efforts)?;
            for (outcome, count) in summary.outcomes {
                writeln!(out, "  {outcome:?}: {count}")?;
            }
        }
        writeln!(
            out,
            "Scan gaps (all files): unattributed dropped records={carried_drops}; malformed, oversized or incomplete lines={malformed_lines}; read errors={read_errors}"
        )?;
        Ok(())
    }
}

impl Summary {
    fn record(&mut self, outcome: String, elapsed_ms: u64, http_attempted: bool, fallback: bool) {
        self.fallbacks += u64::from(fallback);
        if http_attempted {
            self.attempts += 1;
            *self.latency_ms.entry(elapsed_ms).or_default() += 1;
            self.max_elapsed_ms = self.max_elapsed_ms.max(elapsed_ms);
        }
        match outcome.as_str() {
            "changed" | "unchanged" | "selected" => self.decisions += 1,
            reason if reason.starts_with("skip_") => self.skips += 1,
            reason if reason.starts_with("timeout_") => self.timeouts += 1,
            reason if reason.starts_with("error_") => self.errors += 1,
            _ => {}
        }
        *self.outcomes.entry(outcome).or_default() += 1;
    }
}

fn parse_window(value: &str) -> Result<TimeDelta, &'static str> {
    let invalid = "expected a positive duration such as 30m, 24h, or 7d";
    let (amount, unit) = value
        .split_at_checked(value.len().saturating_sub(1))
        .ok_or(invalid)?;
    let amount = amount.parse::<i64>().map_err(|_| invalid)?;
    let seconds = match unit {
        "s" => 1,
        "m" => 60,
        "h" => 3600,
        "d" => 86400,
        "w" => 604800,
        _ => return Err(invalid),
    };
    amount
        .checked_mul(seconds)
        .filter(|seconds| *seconds > 0)
        .and_then(TimeDelta::try_seconds)
        .ok_or(invalid)
}
