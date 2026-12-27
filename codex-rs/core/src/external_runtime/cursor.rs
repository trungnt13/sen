//! Projects Cursor SDK text and reasoning into the ASM transcript.

use super::ExternalSession;
use super::Linkage;
use super::NativeMailbox;
use super::RuntimeProcess;
use super::SessionStart;
use super::completion::record_spending_usage;
use super::cursor_mail::Delivery;
use super::events::MessageStream;
use super::events::clear_native_context_usage;
use super::events::complete_message;
use super::events::emit_message_started;
use crate::session::TokenUsageContext;
use crate::session::session::Session;
use crate::session::turn_context::TurnContext;
use anyhow::Context;
use codex_async_utils::OrCancelExt;
use codex_external_runtime::CursorReplay;
use codex_protocol::ResponseItemId;
use codex_protocol::items::ReasoningItem;
use codex_protocol::items::TurnItem;
use codex_protocol::models::ReasoningItemContent;
use codex_protocol::models::ResponseItem;
use codex_protocol::protocol::AgentMessageContentDeltaEvent;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::ReasoningRawContentDeltaEvent;
use codex_protocol::protocol::StreamErrorEvent;
use codex_protocol::protocol::TokenUsage;
use codex_protocol::protocol::WarningEvent;
use serde_json::Value;
use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

pub(super) const RECOVERY_CONTEXT: &str = "SEN recovery context: The previous attempt at this \
    request was interrupted. Some tool actions may already have taken effect. Continue the \
    original request from the current state and use your judgment about what still needs doing.";

/// Only a matched run result and reconciled input can advance durable linkage.
#[tracing::instrument(skip_all)]
pub(super) async fn finalize(
    runtime: &mut ExternalSession,
    cancellation: &CancellationToken,
) -> anyhow::Result<bool> {
    let RuntimeProcess::Cursor(process) = &mut runtime.runtime else {
        return Ok(true);
    };
    if process.is_finalizing() {
        let Some(checkpoint) = process.finalize_previous(cancellation).await? else {
            return Ok(false);
        };
        if runtime.cursor_input_confirmed {
            runtime.checkpoint.cursor_checkpoint = Some(checkpoint);
            super::save_reconciled_checkpoint(
                runtime, /*generation*/ None, /*successful*/ true,
            )?;
        }
    }
    Ok(true)
}

#[tracing::instrument(skip_all)]
pub(super) async fn prepare_prompt(
    session: &Session,
    turn: &TurnContext,
    runtime: &mut ExternalSession,
    replay: Option<(CursorReplay, Duration)>,
    cancellation: &CancellationToken,
) -> anyhow::Result<()> {
    if let Some((replay, delay)) = replay {
        session.send_event(turn, EventMsg::Warning(WarningEvent {
            message: format!("Cursor transport failed. Replaying this turn in {}s; tool actions may run again.", delay.as_secs()),
        })).await;
        tokio::time::sleep(delay)
            .or_cancel(cancellation)
            .await
            .map_err(|_| anyhow::anyhow!("Cursor replay cancelled"))?;
        if matches!(replay, CursorReplay::Warm) {
            return Ok(());
        }
    } else {
        if finalize(runtime, cancellation).await? {
            return Ok(());
        }
        session.send_event(turn, EventMsg::Warning(WarningEvent {
            message: "Cursor did not confirm the previous turn was saved. SEN stopped it and will recover without resending the previous prompt.".to_owned(),
        })).await;
    }
    runtime.runtime = ExternalSession::spawn_runtime(
        &runtime.bridge,
        session.get_prompt_base_instructions().await.text,
        session,
        turn,
        &runtime.checkpoint,
        SessionStart::Resume {
            id: runtime.checkpoint.session_id.clone(),
        },
        matches!(runtime.linkage, Linkage::Saved).then_some(runtime.checkpoint_path.as_path()),
        runtime._lock.is_some(),
    )
    .or_cancel(cancellation)
    .await
    .map_err(|_| anyhow::anyhow!("Cursor recovery cancelled"))??;
    Ok(())
}

pub(super) struct CursorThinking {
    id: ResponseItemId,
    text: String,
}

#[expect(
    clippy::await_holding_invalid_type,
    reason = "Serializing the summary clear with bridge samples prevents clearing a newer usage report"
)]
#[tracing::instrument(skip_all)]
pub(super) async fn record_cursor_frame(
    session: &Arc<Session>,
    turn: &Arc<TurnContext>,
    frame: &Value,
    stream: &mut MessageStream,
) -> anyhow::Result<Option<String>> {
    let kind = frame["type"].as_str();
    match kind {
        Some("steer_ack") => {
            // The Cursor transport only forwards ACKs for the matching wire submission.
            let order = stream
                .pending_steer
                .take()
                .context("Unexpected Cursor steer acknowledgement")?;
            let confirmed = frame["outcome"] == "delivered";
            // Don't send later inputs live if the queue head may not have been delivered.
            stream.steer_declined = !confirmed;
            if frame["outcome"] != "declined" {
                let delivery = turn
                    .extension_data
                    .get::<NativeMailbox>()
                    .context("Cursor input boundary missing")?
                    .append(session, turn, Delivery::Steer { order, confirmed })
                    .await;
                if let Err(error) = delivery {
                    if session
                        .active_turn
                        .lock()
                        .await
                        .as_ref()
                        .is_some_and(|slot| slot.task_for(turn).is_some())
                    {
                        return Err(error);
                    }
                    // Stop detaches the queue before the Cursor cancellation arrives.
                    tracing::warn!(%error, "Cursor steer could not be reconciled after Stop");
                    session.send_event(turn, EventMsg::Warning(WarningEvent {
                        message: "Cursor may have received your steer before the interruption. Check before resending it.".to_owned(),
                    })).await;
                }
            }
            return Ok(None);
        }
        Some("request_usage") => {
            publish_sample(session, turn, &frame["sample"]).await;
            return Ok(None);
        }
        Some("agy_response") => {
            session.record_model_response().await;
            return Ok(None);
        }
        Some("agy_context_summary" | "cursor_context_summary") => {
            let message = if kind == Some("agy_context_summary") {
                clear_native_context_usage(session, turn).await;
                "Antigravity compacted its native context. SEN did not open a Memento window."
            } else {
                let through_sample = frame["through_sample"]
                    .as_u64()
                    .context("Cursor context summary omitted its usage boundary")?;
                let run = turn
                    .extension_data
                    .get::<NativeMailbox>()
                    .context("Cursor context summary has no active run")?;
                let mut requests = run.requests.lock().await;
                if requests.note_summary(through_sample) {
                    clear_native_context_usage(session, turn).await;
                }
                if frame["fallback"] == true {
                    "Cursor trimmed its native transcript after summarization failed. SEN did not open a Memento window."
                } else {
                    "Cursor compacted its native context. SEN did not open a Memento window."
                }
            };
            session.rearm_native_token_budget_reminders(turn).await;
            session
                .send_event(
                    turn,
                    EventMsg::Warning(WarningEvent {
                        message: message.to_owned(),
                    }),
                )
                .await;
            return Ok(None);
        }
        Some("connection") => {
            if let Some(attempt) = frame["attempt"].as_u64() {
                session
                    .send_event(
                        turn,
                        EventMsg::StreamError(StreamErrorEvent {
                            message: format!("Cursor SDK reconnecting (attempt {attempt})"),
                            codex_error_info: None,
                            additional_details: None,
                        }),
                    )
                    .await;
            } else {
                tracing::info!("Cursor SDK reconnected");
            }
            return Ok(None);
        }
        Some("assistant_end") => {
            return complete_cursor_message(session, turn, stream).await;
        }
        Some("thinking_end") => {
            complete_cursor_thinking(session, turn, stream).await;
            return Ok(None);
        }
        _ => {}
    }
    let Some(delta) = frame["text"].as_str().filter(|text| !text.is_empty()) else {
        return Ok(None);
    };
    match kind {
        Some("assistant_delta") => {
            complete_cursor_thinking(session, turn, stream).await;
            let id = stream
                .id
                .get_or_insert_with(|| session.context_ids.next_item("msg").to_string());
            if !stream.started {
                emit_message_started(session, turn, id).await;
                stream.started = true;
            }
            stream.text.push_str(delta);
            session
                .send_event(
                    turn,
                    EventMsg::AgentMessageContentDelta(AgentMessageContentDeltaEvent {
                        thread_id: session.thread_id().to_string(),
                        turn_id: turn.sub_id.clone(),
                        item_id: id.clone(),
                        delta: delta.to_owned(),
                        content_format: None,
                    }),
                )
                .await;
            Ok(None)
        }
        Some("thinking_delta") => {
            let message = if stream.started {
                complete_message(session, turn, stream).await?
            } else {
                None
            };
            if stream.cursor_thinking.is_none() {
                let id = session.context_ids.next_item("rs");
                session
                    .emit_turn_item_started(
                        turn,
                        &TurnItem::Reasoning(ReasoningItem {
                            id: id.to_string(),
                            summary_text: Vec::new(),
                            raw_content: Vec::new(),
                        }),
                    )
                    .await;
                stream.cursor_thinking = Some(CursorThinking {
                    id,
                    text: String::new(),
                });
            }
            let thinking = stream.cursor_thinking.as_mut().expect("reasoning started");
            thinking.text.push_str(delta);
            session
                .send_event(
                    turn,
                    EventMsg::ReasoningRawContentDelta(ReasoningRawContentDeltaEvent {
                        thread_id: session.thread_id().to_string(),
                        turn_id: turn.sub_id.clone(),
                        item_id: thinking.id.to_string(),
                        delta: delta.to_owned(),
                        content_index: 0,
                    }),
                )
                .await;
            Ok(message)
        }
        _ => Ok(None),
    }
}

#[tracing::instrument(skip_all)]
pub(super) async fn complete_cursor_message(
    session: &Session,
    turn: &TurnContext,
    stream: &mut MessageStream,
) -> anyhow::Result<Option<String>> {
    complete_cursor_thinking(session, turn, stream).await;
    if stream.started {
        complete_message(session, turn, stream).await
    } else {
        Ok(None)
    }
}

#[tracing::instrument(skip_all)]
async fn complete_cursor_thinking(
    session: &Session,
    turn: &TurnContext,
    stream: &mut MessageStream,
) {
    let Some(CursorThinking { id, text }) = stream.cursor_thinking.take() else {
        return;
    };
    let item_id = id.to_string();
    let item = ResponseItem::Reasoning {
        id: Some(id),
        summary: Vec::new(),
        content: Some(vec![ReasoningItemContent::ReasoningText {
            text: text.clone(),
        }]),
        encrypted_content: None,
        internal_chat_message_metadata_passthrough: None,
    };
    session
        .record_conversation_items(turn, &turn.capture_current_model_info(), &[item])
        .await;
    session
        .emit_turn_item_completed(
            turn,
            TurnItem::Reasoning(ReasoningItem {
                id: item_id,
                summary_text: Vec::new(),
                raw_content: vec![text],
            }),
        )
        .await;
}

// Scoped to one SDK run, including when a replay restarts numbering at one.
// Callbacks can overtake stdout: count late samples without rewinding context.
#[derive(Default)]
pub(super) struct RequestUsage {
    seen: BTreeSet<u64>,
    // Pre-summary samples still count toward spending, not the current context.
    summary_through: Option<u64>,
    pub(super) counted: TokenUsage,
    pub(super) budget_error: Option<codex_protocol::error::CodexErr>,
}

impl RequestUsage {
    fn note_summary(&mut self, through_sample: u64) -> bool {
        if self
            .summary_through
            .is_some_and(|previous| previous >= through_sample)
        {
            return false;
        }
        self.summary_through = Some(through_sample);
        self.seen
            .last()
            .is_none_or(|&index| index <= through_sample)
    }
}

#[tracing::instrument(skip_all)]
pub(super) async fn publish_sample(session: &Session, turn: &TurnContext, sample: &Value) {
    let Some(run) = turn.extension_data.get::<NativeMailbox>() else {
        return;
    };
    let mut requests = run.requests.lock().await;
    if let Some(through_sample) = sample["summaryThrough"].as_u64()
        && requests.note_summary(through_sample)
    {
        clear_native_context_usage(session, turn).await;
    }
    let Some(index) = sample["index"].as_u64() else {
        return;
    };
    if !requests.seen.insert(index) {
        return;
    }
    session.record_model_response().await;
    let usage = reported_usage(&sample["usage"]);
    if let Some(usage) = usage.as_ref() {
        requests.counted.add_assign(usage);
        // Use the same response path as other native completions. It also supplies
        // turn summaries and durable records, even if the SDK run never finishes.
        let id = sample["modelCallId"]
            .as_str()
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        if let Err(error) = record_spending_usage(
            session,
            turn,
            Some(&id),
            Some(usage),
            TokenUsageContext::AggregateSpending,
        )
        .await
        {
            requests.budget_error.get_or_insert(error);
        }
    }
    if requests
        .summary_through
        .is_none_or(|through| index > through)
        && requests.seen.last() == Some(&index)
    {
        let latest = usage.filter(|usage| {
            usage.input_tokens > 0 && usage.cached_input_tokens <= usage.input_tokens
        });
        let window = latest
            .as_ref()
            .and_then(|_| turn.cursor_status_context_window());
        session
            .record_native_context_usage(
                turn,
                Some(&turn.model_info().slug),
                latest.unwrap_or_default(),
                window,
            )
            .await;
    }
    session
        .send_token_count_event(turn, /*output_tokens_per_second*/ None)
        .await;
}

pub(super) fn reported_usage(usage: &Value) -> Option<TokenUsage> {
    let count = |field: &str| usage[field].as_i64().filter(|count| *count >= 0);
    let input_tokens = count("inputTokens")?;
    let output_tokens = count("outputTokens")?;
    let reasoning_output_tokens = if usage.get("reasoningTokens").is_some() {
        count("reasoningTokens").filter(|count| *count <= output_tokens)?
    } else {
        // The SDK reports reasoning only when available; TokenUsage has no optional counter.
        0
    };
    Some(TokenUsage {
        input_tokens,
        cached_input_tokens: count("cacheReadTokens")?,
        cache_write_input_tokens: count("cacheWriteTokens")?,
        output_tokens,
        reasoning_output_tokens,
        total_tokens: input_tokens.checked_add(output_tokens)?,
        codex_rollout_budget_units: None,
    })
}
