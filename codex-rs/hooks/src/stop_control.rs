use std::io::Write;
use std::sync::Arc;

use anyhow::Context;
use anyhow::Result;
use codex_protocol::protocol::HookOutputEntry;
use codex_protocol::protocol::HookOutputEntryKind;
use codex_protocol::protocol::HookRunStatus;
use codex_protocol::protocol::HookRunSummary;
use codex_utils_output_truncation::TruncationPolicy;
use codex_utils_output_truncation::approx_token_count;
use codex_utils_output_truncation::formatted_truncate_text;
use serde::Deserialize;
use serde_json::Value;

const STOP_FEEDBACK_TOKEN_LIMIT: usize = 2_500;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct StopControl {
    #[serde(default = "default_continue")]
    r#continue: bool,
    stop_reason: Option<String>,
    decision: Option<StopDecision>,
    reason: Option<String>,
    system_message: Option<String>,
    #[serde(default, rename = "suppressOutput")]
    _suppress_output: bool,
}

fn default_continue() -> bool {
    true
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
enum StopDecision {
    Block,
}

/// Applies the local Stop control and returns feedback only when the turn should continue.
pub(crate) fn parse(content: &[Value], run: &mut HookRunSummary) -> Result<Option<String>> {
    let output = content
        .iter()
        .filter(|block| block.get("type").and_then(Value::as_str) == Some("text"))
        .filter_map(|block| block.get("text").and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join("\n");
    let output = output.trim();
    if output.is_empty() {
        return Ok(None);
    }
    let invalid_output = || {
        format!(
            "hook returned invalid {:?} hook JSON output",
            run.event_name
        )
    };
    anyhow::ensure!(output.starts_with('{'), "{}", invalid_output());
    let control: StopControl = serde_json::from_str(output).with_context(invalid_output)?;
    if let Some(text) = control.system_message {
        run.entries.push(HookOutputEntry {
            kind: HookOutputEntryKind::Warning,
            text,
        });
    }
    if !control.r#continue {
        run.status = HookRunStatus::Stopped;
        if let Some(text) = control.stop_reason {
            run.entries.push(HookOutputEntry {
                kind: HookOutputEntryKind::Stop,
                text,
            });
        }
    } else if let Some(StopDecision::Block) = control.decision {
        let text = control
            .reason
            .as_deref()
            .map(str::trim)
            .filter(|reason| !reason.is_empty())
            .with_context(|| {
                format!(
                    "{:?} hook returned decision:block without a non-empty reason",
                    run.event_name
                )
            })?
            .to_string();
        run.status = HookRunStatus::Blocked;
        run.entries.push(HookOutputEntry {
            kind: HookOutputEntryKind::Feedback,
            text: text.clone(),
        });
        return Ok(Some(text));
    }
    Ok(None)
}

/// Bounds the model-visible continuation, preserving oversized feedback in a private file.
#[tracing::instrument(skip_all)]
pub(crate) async fn preview(text: String) -> String {
    if approx_token_count(&text) <= STOP_FEEDBACK_TOKEN_LIMIT {
        return text;
    }
    let text = Arc::new(text);
    let full_text = Arc::clone(&text);
    let result = tokio::task::spawn_blocking(move || -> Result<_> {
        let mut file = tempfile::Builder::new()
            .prefix("sen-stop-hook-")
            .suffix(".txt")
            .tempfile()?;
        file.write_all(full_text.as_bytes())?;
        let (_, path) = file.keep()?;
        Ok(path)
    })
    .await
    .context("Stop hook output spill task failed")
    .and_then(std::convert::identity);
    let footer = match result {
        Ok(path) => format!("\n\nFull hook output saved to: {}", path.display()),
        Err(error) => {
            tracing::warn!(%error, "failed to spill Stop hook output");
            String::new()
        }
    };
    let policy = TruncationPolicy::Tokens(
        STOP_FEEDBACK_TOKEN_LIMIT.saturating_sub(approx_token_count(&footer)),
    );
    format!("{}{footer}", formatted_truncate_text(&text, policy))
}
