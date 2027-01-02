use super::state::claude_model_id;
use super::state::claude_selected_model;
use crate::session::session::Session;
use crate::session::turn_context::TurnContext;
use crate::stream_events_utils::TurnItemContext;
use crate::stream_events_utils::finalize_non_tool_response_item;
use codex_protocol::items::AgentMessageItem;
use codex_protocol::items::TurnItem;
use codex_protocol::models::MessagePhase;
use codex_protocol::protocol::AgentMessageContentDeltaEvent;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::TokenUsage;
use codex_protocol::protocol::WarningEvent;
use serde_json::Value;
use serde_json::json;
use std::time::Instant;

#[derive(Default)]
pub(super) struct MessageStream {
    /// Claude results, each with its model if only one answered.
    pub(super) results: Vec<(Value, Option<String>)>,
    /// Models that answered since the last result.
    pub(super) models: std::collections::BTreeSet<String>,
    pub(super) activity: super::activity::ActivityStream,
    pub(super) id: Option<String>,
    pub(super) text: String,
    pub(super) submitted_steering_count: usize,
    pub(super) claude_steering_starts: Vec<usize>,
    pub(super) steer_selections: Option<super::continuation::SelectionLoad>,
    /// Session ID the runtime reported instead of the saved one.
    pub(super) session_id: Option<String>,
    pub(super) started: bool,
    /// Claude wrote this message's thinking text as progress updates for the user.
    thinking_is_update: bool,
    pub(super) phase: Option<MessagePhase>,
    pub(super) final_answer: Option<String>,
    generation_started_at: Option<Instant>,
    non_reasoning_tokens: Option<i64>,
    pub(super) output_tps: Option<f64>,
    pub(super) pending_steer: Option<u64>,
    pub(super) steer_declined: bool,
    pub(super) model_switch_reported: bool,
    pub(super) cursor_thinking: Option<super::cursor::CursorThinking>,
}

/// Start of the latest Claude request, which refreshes its prompt cache.
pub(crate) struct ClaudeCacheRefresh(pub(crate) Instant);

pub(super) struct RequestContext {
    pub(super) model: String,
    pub(super) usage: TokenUsage,
}

impl MessageStream {
    pub(super) fn push_result(&mut self, result: Value) {
        let mut models = std::mem::take(&mut self.models);
        let model = models.pop_first().filter(|_| models.is_empty());
        self.results.push((result, model));
    }
}

#[tracing::instrument(skip_all)]
pub(super) async fn record_assistant_frame(
    session: &Session,
    turn: &TurnContext,
    frame: &Value,
    stream: &mut MessageStream,
) -> anyhow::Result<Option<String>> {
    if frame["type"] == "system"
        && frame["subtype"] == "compact_boundary"
        && frame["parent_tool_use_id"].is_null()
    {
        clear_native_context_usage(session, turn).await;
        session.rearm_native_token_budget_reminders().await;
        session.send_event(turn, EventMsg::Warning(WarningEvent {
            message: "Claude compacted its native context. SEN re-armed context budget reminders; no Memento window was installed.".to_owned(),
        })).await;
    }
    if frame["type"] == "system"
        && matches!(
            frame["subtype"].as_str(),
            Some("model_refusal_fallback" | "model_fallback")
        )
        && frame["parent_tool_use_id"].is_null()
        && let Some(reason) = frame["content"].as_str().filter(|text| !text.is_empty())
    {
        stream.model_switch_reported = true;
        let message = format!("Claude switched models: {reason}");
        session
            .send_event(turn, EventMsg::Warning(WarningEvent { message }))
            .await;
    }
    if frame["parent_tool_use_id"].is_null() && frame["type"] == "stream_event" {
        let event = &frame["event"];
        match event["type"].as_str() {
            Some("message_start") => {
                stream.generation_started_at = None;
                stream.non_reasoning_tokens = None;
                stream.phase = None;
                turn.extension_data
                    .insert(ClaudeCacheRefresh(Instant::now()));
            }
            Some("content_block_delta") => {
                let delta = &event["delta"];
                let output = match delta["type"].as_str() {
                    Some("text_delta") => delta["text"].as_str(),
                    Some("input_json_delta") => delta["partial_json"].as_str(),
                    _ => None,
                };
                if output.is_some_and(|text| !text.is_empty())
                    && stream.generation_started_at.is_none()
                {
                    stream.generation_started_at = Some(Instant::now());
                }
            }
            Some("message_delta") => {
                let stop_reason = event["delta"]["stop_reason"].as_str();
                stream.phase = matches!(stop_reason, Some("end_turn" | "stop_sequence"))
                    .then_some(MessagePhase::FinalAnswer);
                let usage = &event["usage"];
                stream.non_reasoning_tokens = (|| {
                    if !matches!(stop_reason, Some("end_turn" | "tool_use")) {
                        return None;
                    }
                    let output = usage["output_tokens"].as_i64()?;
                    let thinking = usage["output_tokens_details"]["thinking_tokens"].as_i64()?;
                    (thinking >= 0).then_some(())?;
                    output.checked_sub(thinking).filter(|tokens| *tokens > 0)
                })();
            }
            Some("message_stop") => {
                if let Some((start, tokens)) = stream
                    .generation_started_at
                    .take()
                    .zip(stream.non_reasoning_tokens.take())
                {
                    let duration = start.elapsed().as_millis();
                    if duration > 0 {
                        stream.output_tps = Some(tokens as f64 * 1_000.0 / duration as f64);
                    }
                }
            }
            _ => {}
        }
    }
    stream.activity.record(session, turn, frame).await?;
    // Native Claude agents have their own streams; do not present them as this thread.
    if !frame["parent_tool_use_id"].is_null() {
        return Ok(None);
    }
    let message = if frame["type"] == "assistant" {
        Some(&frame["message"])
    } else if frame["type"] == "stream_event" && frame["event"]["type"] == "message_start" {
        Some(&frame["event"]["message"])
    } else {
        None
    };
    if let Some(message) = message {
        if let Some(model) = message["model"]
            .as_str()
            .filter(|model| *model != "<synthetic>")
        {
            let model = claude_model_id(&turn.model_info().slug, model);
            stream.models.insert(model);
        }
        let context = (|| {
            let model = message["model"].as_str()?.to_owned();
            let usage = &message["usage"];
            let uncached = usage["input_tokens"]
                .as_i64()
                .filter(|tokens| *tokens >= 0)?;
            let cached = usage["cache_read_input_tokens"]
                .as_i64()
                .filter(|tokens| *tokens >= 0)?;
            let written = usage["cache_creation_input_tokens"]
                .as_i64()
                .filter(|tokens| *tokens >= 0)?;
            let input = uncached.checked_add(cached)?.checked_add(written)?;
            Some(RequestContext {
                model,
                // Claude's context fill excludes output; spending is tracked separately.
                usage: TokenUsage {
                    input_tokens: input,
                    cached_input_tokens: cached,
                    cache_write_input_tokens: written,
                    total_tokens: input,
                    ..TokenUsage::default()
                },
            })
        })();
        if let Some(context) = context {
            // A switch can outlive the turn that reported it, so check what actually ran.
            let selected = &turn.model_info().slug;
            let model = claude_model_id(selected, &context.model);
            if !stream.model_switch_reported
                && model != *selected
                && claude_selected_model(selected).is_some()
            {
                stream.model_switch_reported = true;
                let message =
                    format!("Claude is answering with {model}, not the selected {selected}.");
                session
                    .send_event(turn, EventMsg::Warning(WarningEvent { message }))
                    .await;
            }
            turn.extension_data.insert(context);
        } else {
            turn.extension_data.remove::<RequestContext>();
        }
    }
    if frame["type"] == "stream_event" {
        let event = &frame["event"];
        if event["type"] == "message_start" {
            stream.id = event["message"]["id"].as_str().map(str::to_owned);
            stream.text.clear();
            stream.started = false;
            stream.thinking_is_update = frame["thinking_display"] == "updates";
            return Ok(None);
        }
        let delta = &event["delta"];
        let text = match delta["type"].as_str() {
            Some("text_delta") => delta["text"].as_str(),
            // Claude sends either an update or ordinary text before a tool call.
            // Private thinking arrives empty in this mode.
            Some("thinking_delta") if stream.thinking_is_update => {
                delta["thinking"].as_str().filter(|text| !text.is_empty())
            }
            _ => None,
        };
        if let (Some(id), Some(delta)) = (stream.id.as_ref(), text) {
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
            return Ok(None);
        }
        if event["type"] != "message_stop" {
            return Ok(None);
        }
    } else if frame["type"] == "assistant" && stream.id.is_none() {
        // Without streaming, each assistant frame supplies its complete text block.
        stream.id = frame["uuid"].as_str().map(str::to_owned);
        stream.phase = matches!(
            frame["message"]["stop_reason"].as_str(),
            Some("end_turn" | "stop_sequence")
        )
        .then_some(MessagePhase::FinalAnswer);
        stream.text = frame["message"]["content"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|part| part["type"] == "text")
            .filter_map(|part| part["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n");
    } else {
        // The CLI emits assistant frames per block, before message_stop; deltas own that text.
        return Ok(None);
    }
    complete_message(session, turn, stream).await
}

#[tracing::instrument(skip_all)]
pub(crate) async fn clear_native_context_usage(session: &Session, turn: &TurnContext) {
    turn.extension_data.remove::<RequestContext>();
    session
        .record_native_context_usage(
            turn,
            /*model*/ None,
            TokenUsage::default(),
            /*window*/ None,
        )
        .await;
    session
        .send_token_count_event(turn, /*output_tokens_per_second*/ None)
        .await;
}

/// Records the streamed assistant message, if any, as one completed transcript item.
pub(super) async fn complete_message(
    session: &Session,
    turn: &TurnContext,
    stream: &mut MessageStream,
) -> anyhow::Result<Option<String>> {
    let id = stream
        .id
        .take()
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let text = std::mem::take(&mut stream.text);
    // A vendor acknowledgement before rollover is not the SEN turn's final answer.
    let phase = stream
        .phase
        .take()
        .filter(|_| !turn.reset_pending())
        .unwrap_or(MessagePhase::Commentary);
    if text.is_empty() {
        stream.started = false;
        return Ok(None);
    }
    let item = serde_json::from_value(
        json!({"type":"message","id":id,"role":"assistant","phase":phase,
        "content":[{"type":"output_text","text":text}]}),
    )?;
    let finalized = finalize_non_tool_response_item(session, TurnItemContext::Native(turn), &item)
        .await
        .expect("assistant response item has a transcript projection");
    if !stream.started {
        emit_message_started(session, turn, &id).await;
    }
    stream.started = false;
    session
        .record_conversation_items(turn, &turn.capture_current_model_info(), &[item])
        .await;
    session
        .emit_turn_item_completed(turn, finalized.turn_item)
        .await;
    let Some(answer) = finalized.facts.last_agent_message else {
        return Ok(None);
    };
    if answer.is_final_answer {
        stream.final_answer = Some(answer.text.clone());
    }
    Ok(Some(answer.text))
}

pub(super) async fn emit_message_started(session: &Session, turn: &TurnContext, id: &str) {
    session
        .emit_turn_item_started(
            turn,
            &TurnItem::AgentMessage(AgentMessageItem {
                id: id.to_owned(),
                content: Vec::new(),
                phase: None,
                memory_citation: None,
                moderation: None,
                delivery: None,
                questions: None,
                content_format: None,
                rendering: None,
                file_environment: turn.initial_environments.message_file_environment(),
            }),
        )
        .await;
}
