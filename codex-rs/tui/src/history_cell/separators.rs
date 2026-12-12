//! Subtle completion timestamps, elapsed durations, and runtime metrics for transcript history.

use super::*;
use crate::status::format_tokens_compact;
use chrono::DateTime;
use chrono::Datelike;
use chrono::Local;
use chrono::NaiveDate;
use codex_app_server_protocol::TokenUsageBreakdown;
use codex_app_server_protocol::Turn;
use codex_protocol::ThreadId;
use std::collections::HashMap;

/// Completion metadata shown after the assistant's final response.
///
/// The timestamp records when the turn actually finished, including when restored from history.
/// Times use the local 24-hour clock; other local days include the date and other years the year.
/// Known durations are always shown; sub-second durations display as less than one second.
/// Absent metadata occupies no transcript rows.
/// The display date is fixed at construction so crossing midnight cannot invalidate cached heights;
/// restoring the conversation constructs new cells and refreshes whether the timestamp needs a date.
#[derive(Debug)]
pub struct FinalMessageSeparator {
    pub(crate) turn_id: Option<String>,
    elapsed_seconds: Option<u64>,
    token_usage: Option<TokenUsageBreakdown>,
    session_id: Option<ThreadId>,
    agent_count: Option<usize>,
    runtime_metrics: Option<RuntimeMetricsSummary>,
    completed_at: Option<DateTime<Local>>,
    display_date: NaiveDate,
}
impl FinalMessageSeparator {
    /// Full-screen transcripts also use untimed separators to identify completed turns.
    pub(crate) fn from_turn_once(
        turn: &Turn,
        thread_id: Option<ThreadId>,
        rendered_completion_turn_ids: &mut HashMap<String, bool>,
        fallback_elapsed: Option<std::time::Duration>,
        fallback_completed_at: Option<DateTime<Local>>,
    ) -> Option<Self> {
        let elapsed_seconds = turn
            .duration_ms
            .and_then(|duration| u64::try_from(duration).ok())
            .map(|duration| duration / 1_000)
            .or_else(|| fallback_elapsed.map(|elapsed| elapsed.as_secs()));
        let completed_at = turn
            .completed_at
            .and_then(|timestamp| DateTime::from_timestamp(timestamp, /*nsecs*/ 0))
            .map(|timestamp| timestamp.with_timezone(&Local))
            .or(fallback_completed_at);
        let has_label =
            completed_at.is_some() || elapsed_seconds.is_some() || turn.token_usage.is_some();
        if rendered_completion_turn_ids
            .get(&turn.id)
            .is_some_and(|labeled| *labeled || !has_label)
        {
            return None;
        }
        rendered_completion_turn_ids.insert(turn.id.clone(), has_label);
        let cell = Self::new(elapsed_seconds, /*runtime_metrics*/ None)
            .with_token_usage(turn.token_usage.clone())
            .with_session_id(thread_id)
            .with_turn_id(turn.id.clone());
        Some(match completed_at {
            Some(completed_at) => cell.with_completed_at(completed_at),
            None => cell,
        })
    }

    /// Creates completion metadata using the protocol turn duration when available.
    pub(crate) fn new(
        elapsed_seconds: Option<u64>,
        runtime_metrics: Option<RuntimeMetricsSummary>,
    ) -> Self {
        Self {
            elapsed_seconds,
            token_usage: None,
            session_id: None,
            turn_id: None,
            agent_count: None,
            runtime_metrics,
            completed_at: None,
            display_date: Local::now().date_naive(),
        }
    }

    pub(crate) fn with_completed_at(mut self, completed_at: DateTime<Local>) -> Self {
        self.completed_at = Some(completed_at);
        self
    }

    pub(crate) fn with_runtime_metrics(
        mut self,
        runtime_metrics: Option<RuntimeMetricsSummary>,
    ) -> Self {
        self.runtime_metrics = runtime_metrics;
        self
    }

    pub(crate) fn with_token_usage(mut self, token_usage: Option<TokenUsageBreakdown>) -> Self {
        self.token_usage = token_usage;
        self
    }

    pub(crate) fn with_session_id(mut self, session_id: Option<ThreadId>) -> Self {
        self.session_id = session_id;
        self
    }

    pub(crate) fn with_turn_id(mut self, turn_id: String) -> Self {
        self.turn_id = Some(turn_id);
        self
    }

    pub(crate) fn session_turn(&self) -> Option<(ThreadId, &str)> {
        Some((self.session_id?, self.turn_id.as_deref()?))
    }

    pub(crate) fn set_agent_count(&mut self, agent_count: Option<usize>) {
        self.agent_count = agent_count;
    }

    pub(crate) fn display_label(&self) -> Option<String> {
        self.label(self.display_date)
    }

    fn label(&self, today: NaiveDate) -> Option<String> {
        let mut label_parts = Vec::new();
        if let Some(elapsed_seconds) = self.elapsed_seconds {
            let hours = elapsed_seconds / 3_600;
            let minutes = (elapsed_seconds % 3_600) / 60;
            let seconds = elapsed_seconds % 60;
            let elapsed = if hours > 0 {
                format!("{hours}h {minutes}m {seconds}s")
            } else if minutes > 0 {
                format!("{minutes}m {seconds}s")
            } else if seconds == 0 {
                "<1s".to_string()
            } else {
                format!("{seconds}s")
            };
            label_parts.push(format!("Worked {elapsed}"));
        }
        if let Some(completed_at) = self.completed_at {
            let format = if completed_at.date_naive() == today {
                "%H:%M"
            } else if completed_at.year() == today.year() {
                "%b %-d at %H:%M"
            } else {
                "%b %-d, %Y at %H:%M"
            };
            label_parts.push(completed_at.format(format).to_string());
        }
        if let Some(metrics_label) = self.runtime_metrics.and_then(runtime_metrics_label) {
            label_parts.push(metrics_label);
        }
        if let Some(usage) = &self.token_usage {
            let [input, cached, output, reasoning] = [
                usage.input_tokens,
                usage.cached_input_tokens,
                usage.output_tokens,
                usage.reasoning_output_tokens,
            ]
            .map(|tokens| format_tokens_compact(tokens).to_lowercase());
            label_parts.push(format!("{input} in"));
            label_parts.push(format!("{cached} cc"));
            label_parts.push(format!("{output}|{reasoning} ou"));
        }
        if let Some(agent_count) = self.agent_count {
            label_parts.push(format!("{agent_count}ag"));
        }
        if !label_parts.is_empty()
            && let Some(session_id) = self.session_id
        {
            label_parts.push(session_id.to_string());
        }
        (!label_parts.is_empty()).then(|| label_parts.join(" • "))
    }
}
impl HistoryCell for FinalMessageSeparator {
    fn display_lines(&self, width: u16) -> Vec<Line<'static>> {
        if width == 0 {
            return Vec::new();
        }
        self.display_label()
            .map(|label| {
                let indent = if width > 2 { "  " } else { "" };
                let options = textwrap::Options::new(usize::from(width))
                    .initial_indent(indent)
                    .subsequent_indent(indent);
                textwrap::wrap(&label, options)
                    .into_iter()
                    .map(|line| Line::from(line.into_owned()).dim())
                    .collect()
            })
            .unwrap_or_default()
    }

    fn raw_lines(&self) -> Vec<Line<'static>> {
        self.display_label()
            .map(|label| vec![Line::from(label)])
            .unwrap_or_default()
    }
}

#[cfg(test)]
#[path = "separators_tests.rs"]
mod tests;

pub(crate) fn runtime_metrics_label(summary: RuntimeMetricsSummary) -> Option<String> {
    let mut parts = Vec::new();
    if summary.tool_calls.count > 0 {
        let duration = format_duration_ms(summary.tool_calls.duration_ms);
        let calls = pluralize(summary.tool_calls.count, "call", "calls");
        parts.push(format!(
            "Local tools: {} {calls} ({duration})",
            summary.tool_calls.count
        ));
    }
    if summary.api_calls.count > 0 {
        let duration = format_duration_ms(summary.api_calls.duration_ms);
        let calls = pluralize(summary.api_calls.count, "call", "calls");
        parts.push(format!(
            "Inference: {} {calls} ({duration})",
            summary.api_calls.count
        ));
    }
    if summary.websocket_calls.count > 0 {
        let duration = format_duration_ms(summary.websocket_calls.duration_ms);
        parts.push(format!(
            "WebSocket: {} events send ({duration})",
            summary.websocket_calls.count
        ));
    }
    if summary.streaming_events.count > 0 {
        let duration = format_duration_ms(summary.streaming_events.duration_ms);
        let stream_label = pluralize(summary.streaming_events.count, "Stream", "Streams");
        let events = pluralize(summary.streaming_events.count, "event", "events");
        parts.push(format!(
            "{stream_label}: {} {events} ({duration})",
            summary.streaming_events.count
        ));
    }
    if summary.websocket_events.count > 0 {
        let duration = format_duration_ms(summary.websocket_events.duration_ms);
        parts.push(format!(
            "{} events received ({duration})",
            summary.websocket_events.count
        ));
    }
    if summary.responses_api_overhead_ms > 0 {
        let duration = format_duration_ms(summary.responses_api_overhead_ms);
        parts.push(format!("Responses API overhead: {duration}"));
    }
    if summary.responses_api_inference_time_ms > 0 {
        let duration = format_duration_ms(summary.responses_api_inference_time_ms);
        parts.push(format!("Responses API inference: {duration}"));
    }
    if summary.responses_api_engine_iapi_ttft_ms > 0
        || summary.responses_api_engine_service_ttft_ms > 0
    {
        let mut ttft_parts = Vec::new();
        if summary.responses_api_engine_iapi_ttft_ms > 0 {
            let duration = format_duration_ms(summary.responses_api_engine_iapi_ttft_ms);
            ttft_parts.push(format!("{duration} (iapi)"));
        }
        if summary.responses_api_engine_service_ttft_ms > 0 {
            let duration = format_duration_ms(summary.responses_api_engine_service_ttft_ms);
            ttft_parts.push(format!("{duration} (service)"));
        }
        parts.push(format!("TTFT: {}", ttft_parts.join(" ")));
    }
    if summary.responses_api_engine_iapi_tbt_ms > 0.0
        || summary.responses_api_engine_service_tbt_ms > 0.0
    {
        let mut tbt_parts = Vec::new();
        if summary.responses_api_engine_iapi_tbt_ms > 0.0 {
            let duration =
                format_duration_ms(summary.responses_api_engine_iapi_tbt_ms.round() as u64);
            tbt_parts.push(format!("{duration} (iapi)"));
        }
        if summary.responses_api_engine_service_tbt_ms > 0.0 {
            let duration =
                format_duration_ms(summary.responses_api_engine_service_tbt_ms.round() as u64);
            tbt_parts.push(format!("{duration} (service)"));
        }
        parts.push(format!("TBT: {}", tbt_parts.join(" ")));
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" • "))
    }
}

fn format_duration_ms(duration_ms: u64) -> String {
    if duration_ms >= 1_000 {
        let seconds = duration_ms as f64 / 1_000.0;
        format!("{seconds:.1}s")
    } else {
        format!("{duration_ms}ms")
    }
}

fn pluralize(count: u64, singular: &'static str, plural: &'static str) -> &'static str {
    if count == 1 { singular } else { plural }
}
