use super::ConfirmedInterrupt;
use super::ExternalSession;
use super::Linkage;
use super::RuntimeProcess;
use super::cursor;
use super::events;
use super::state::claude_switched_model;
use super::state::counter_delta;
use super::state::usage_from_counts;
use crate::session::TokenUsageContext;
use crate::session::session::Session;
use crate::session::turn_context::TurnContext;
use anyhow::Context;
use codex_protocol::error::Result as CodexResult;
use codex_protocol::openai_models::NativeRuntime;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::TokenUsage;
use codex_protocol::protocol::WarningEvent;
use serde_json::Value;

#[tracing::instrument(skip_all)]
pub(super) async fn complete_response(
    session: &Session,
    turn: &TurnContext,
    runtime: &mut ExternalSession,
    native_runtime: NativeRuntime,
    mut stream: events::MessageStream,
    outcome: codex_external_runtime::ExternalTurnOutcome,
    generation: Option<u64>,
) -> anyhow::Result<Option<String>> {
    let interrupted = outcome.interrupted;
    if let Some(id) = stream.session_id.take() {
        runtime.checkpoint.session_id = id;
    }
    if native_runtime == NativeRuntime::ClaudeCode {
        let delivered = outcome.submitted_steering_count;
        let starts = &mut stream.claude_steering_starts;
        anyhow::ensure!(
            delivered == starts.len() || (interrupted && delivered < starts.len()),
            "Claude did not reconcile recorded steering messages; explicit recovery is required"
        );
        if delivered < starts.len() {
            // The unread suffix stays in canonical history for the next new input.
            runtime.checkpoint.input_count = starts.swap_remove(delivered);
        }
    }
    let failure = outcome.failure;
    let has_result = outcome.result.is_some();
    let result = outcome.result.unwrap_or(Value::Null);
    let cursor = native_runtime == NativeRuntime::CursorAgent;
    let cursor_finalizing = cursor && result["finalizing"] == true;
    let cumulative_usage = native_runtime == NativeRuntime::ClaudeCode;
    if has_result && cumulative_usage && stream.results.is_empty() {
        stream.results.push(result.clone());
    }
    let mut budget_error = None;
    for response in &stream.results {
        let mut deltas = runtime.measure_usage_delta(response);
        let usage = deltas.as_ref().map(|deltas| {
            let mut total = TokenUsage::default();
            for (_, usage) in deltas {
                total.add_assign(usage);
            }
            total
        });
        // Claude may restore only part of its cost state. Verify a cold delta
        // independently before treating it as a full accounting of this turn.
        let verify_resume = std::mem::take(&mut runtime.verify_resumed_usage);
        let main_usage = claude_main_loop_usage(&response["usage"]);
        if usage.is_none() || (verify_resume && usage != main_usage) {
            let latest = turn.extension_data.get::<events::RequestContext>();
            let model = latest.map_or_else(String::new, |context| context.model.clone());
            deltas = main_usage.clone().map(|usage| vec![(model, usage)]);
            let message = if main_usage.is_some() {
                "Claude reported only main-loop usage that could be verified. Token totals and budgets may exclude auxiliary calls."
            } else {
                "Claude token usage is unavailable for this response: missing, reset or inconsistent counters cannot be counted safely."
            };
            session
                .send_event(
                    turn,
                    EventMsg::Warning(WarningEvent {
                        message: message.to_owned(),
                    }),
                )
                .await;
        }
        let response_id = response["uuid"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        // The selected model keeps the response ID. Any other model gets its own record.
        let selected = &turn.model_info().slug;
        let mut selected_usage = None;
        let mut switched = Vec::new();
        for (model, usage) in deltas.unwrap_or_default() {
            match claude_switched_model(selected, &model) {
                Some(_) if usage.is_zero() => {}
                Some(model) => switched.push((model, usage)),
                None => selected_usage
                    .get_or_insert_with(TokenUsage::default)
                    .add_assign(&usage),
            }
        }
        if switched.is_empty()
            || selected_usage
                .as_ref()
                .is_some_and(|usage| !usage.is_zero())
        {
            if let Err(error) = record_spending_usage(
                session,
                turn,
                Some(&response_id),
                /*model*/ None,
                selected_usage.as_ref(),
                TokenUsageContext::SpendingOnly,
            )
            .await
            {
                budget_error.get_or_insert(error);
            }
        }
        for (model, usage) in switched {
            if let Err(error) = record_spending_usage(
                session,
                turn,
                Some(&format!("{response_id}:{model}")),
                Some(&model),
                Some(&usage),
                TokenUsageContext::SpendingOnly,
            )
            .await
            {
                budget_error.get_or_insert(error);
            }
        }
    }
    if stream.results.is_empty() && cumulative_usage {
        runtime.checkpoint.claude_usage = None;
    }
    if cursor || (native_runtime == NativeRuntime::Agy && has_result) {
        budget_error = record_native_spending_usage(
            session,
            turn,
            runtime,
            &result,
            /*warn_if_missing*/ has_result && !interrupted,
        )
        .await
        .err();
        if native_runtime == NativeRuntime::Agy {
            let latest = agy_last_request_usage(&result).zip(
                runtime
                    .checkpoint
                    .auto_compact_window
                    .filter(|window| *window > 0),
            );
            let (usage, window) = latest.map_or_else(
                || (TokenUsage::default(), None),
                |(usage, window)| (usage, Some(window)),
            );
            session
                .record_native_context_usage(turn, Some(&runtime.checkpoint.model), usage, window)
                .await;
        }
    } else if cumulative_usage {
        let context = turn.extension_data.remove::<events::RequestContext>();
        let model_context_window = context.as_ref().and_then(|context| {
            claude_verified_window(context, &result, runtime.checkpoint.auto_compact_window)
        });
        if model_context_window.is_none() {
            session.send_event(turn, EventMsg::Warning(WarningEvent {
                message: "Claude context fill is unavailable: the latest main request usage or its model context window was not reported.".to_owned(),
            })).await;
        }
        session
            .record_native_context_usage(
                turn,
                context.as_ref().map(|context| context.model.as_str()),
                context
                    .as_ref()
                    .map(|context| context.usage.clone())
                    .unwrap_or_default(),
                model_context_window,
            )
            .await;
        runtime.checkpoint.claude_rollover_input =
            if has_result && !interrupted && failure.is_none() && model_context_window.is_none() {
                context
                    .map(|sample| sample.usage.input_tokens)
                    .filter(|input| *input > 0)
            } else {
                None
            };
    }
    let budget_result = budget_error.map_or(Ok(()), Err);
    session
        .send_token_count_event(turn, stream.output_tps)
        .await;
    session.flush_rollout().await?;
    if !interrupted && let Some(mailbox) = turn.extension_data.remove::<super::NativeMailbox>() {
        runtime.cursor_input_confirmed = mailbox.confirm(&result, &mut runtime.checkpoint).await?;
    }
    let successful = !interrupted && failure.is_none();
    let checkpoint_ready =
        successful && (!cursor || !cursor_finalizing && runtime.cursor_input_confirmed);
    if cursor && checkpoint_ready && matches!(runtime.linkage, Linkage::Saved) {
        let checkpoint = result["checkpoint"]
            .as_str()
            .filter(|id| !id.is_empty())
            .context("Cursor SDK did not confirm the saved conversation checkpoint")?;
        runtime.checkpoint.cursor_checkpoint = Some(checkpoint.to_owned());
    }
    // The answer is final in SEN, but the SDK's resume boundary is still unconfirmed.
    save_reconciled_checkpoint(runtime, generation, checkpoint_ready)?;
    if interrupted {
        if let Err(error) = budget_result {
            tracing::warn!(%error, "Native interrupted-turn accounting failed");
        }
        return Err(ConfirmedInterrupt.into());
    }
    if let Some(failure) = failure {
        if let Err(error) = budget_result {
            tracing::warn!(%error, "Native failed-turn accounting failed");
        }
        return Err(failure.into());
    }
    budget_result?;
    Ok(stream.final_answer)
}

pub(super) fn claude_verified_window(
    context: &events::RequestContext,
    result: &Value,
    launch_window: Option<i64>,
) -> Option<i64> {
    let capacity = result["modelUsage"].get(&context.model)?["contextWindow"]
        .as_i64()
        .filter(|window| *window > 0 && context.usage.input_tokens <= *window)?;
    // Claude can compact before reaching the model's full capacity.
    Some(launch_window.map_or(capacity, |window| window.min(capacity)))
}

fn claude_main_loop_usage(usage: &Value) -> Option<TokenUsage> {
    let count = |field: &str| usage[field].as_i64().filter(|n| *n >= 0);
    usage_from_counts([
        count("input_tokens")?,
        count("cache_read_input_tokens")?,
        count("cache_creation_input_tokens")?,
        count("output_tokens")?,
        usage["output_tokens_details"]["thinking_tokens"].as_i64()?,
    ])
    .filter(|usage| !usage.is_zero())
}

fn agy_usage_delta(baseline: &mut Option<[i64; 4]>, result: &Value) -> Option<TokenUsage> {
    let current = agy_usage_counts(&result["usage"]);
    let previous = std::mem::replace(baseline, current)?;
    agy_token_usage(counter_delta(current?, previous)?)
}

pub(super) fn agy_last_request_usage(result: &Value) -> Option<TokenUsage> {
    agy_usage_counts(&result["last_request_usage"])
        .and_then(agy_token_usage)
        .filter(|usage| usage.input_tokens > 0)
}

fn agy_usage_counts(usage: &Value) -> Option<[i64; 4]> {
    let count = |key: &str| usage[key].as_i64().filter(|count| *count >= 0);
    let output = count("output_tokens")?;
    let thinking = count("thinking_tokens").filter(|thinking| *thinking <= output)?;
    Some([
        count("input_tokens")?,
        count("cache_read_tokens")?,
        output,
        thinking,
    ])
}

fn agy_token_usage([uncached, cached, output, thinking]: [i64; 4]) -> Option<TokenUsage> {
    usage_from_counts([uncached, cached, 0, output, thinking])
}

#[tracing::instrument(skip_all)]
pub(super) async fn record_native_spending_usage(
    session: &Session,
    turn: &TurnContext,
    runtime: &mut ExternalSession,
    result: &Value,
    warn_if_missing: bool,
) -> CodexResult<()> {
    let mut budget_result = Ok(());
    // AGY reports a conversation ID, not a response ID. Give each print result
    // a local receipt as Claude does, so turn and thread ledgers see the same delta.
    let receipt;
    let (response_id, usage, context, missing) = match &runtime.runtime {
        RuntimeProcess::Agy(_) => {
            receipt = format!("agy-{}", uuid::Uuid::new_v4());
            (
                Some(receipt.as_str()),
                agy_usage_delta(&mut runtime.checkpoint.agy_usage, result),
                TokenUsageContext::AggregateSpending,
                "Antigravity token usage is unavailable: cumulative counters or their previous baseline could not be verified.",
            )
        }
        RuntimeProcess::Cursor(_) => {
            // Stop can interrupt forwarding a frame. The result carries the
            // same numbered sample, so it can fill that gap without a second charge.
            if let Some(sample) = result.get("sample") {
                cursor::publish_sample(session, turn, sample).await;
            } else if !result.is_null() && session.token_usage_info().await.is_some() {
                // A run total cannot describe the latest request's context.
                session
                    .record_native_context_usage(
                        turn,
                        /*model*/ None,
                        TokenUsage::default(),
                        /*window*/ None,
                    )
                    .await;
            }
            let mut usage = cursor::reported_usage(&result["usage"]);
            if let Some(run) = turn.extension_data.get::<super::NativeMailbox>() {
                let mut requests = run.requests.lock().await;
                budget_result = requests.budget_error.take().map_or(Ok(()), Err);
                if requests.counted != TokenUsage::default() {
                    let Some(total) = usage else {
                        return budget_result;
                    };
                    let delta = total.delta_since(&requests.counted);
                    if delta == TokenUsage::default() {
                        return budget_result;
                    }
                    usage = Some(delta);
                }
            }
            (
                result["uuid"].as_str(),
                usage,
                TokenUsageContext::AggregateSpending,
                "Cursor SDK did not report token usage for this response.",
            )
        }
        RuntimeProcess::Claude(_) => return Ok(()),
    };
    if warn_if_missing && usage.is_none() {
        session
            .send_event(
                turn,
                EventMsg::Warning(WarningEvent {
                    message: missing.to_owned(),
                }),
            )
            .await;
    }
    budget_result.and(
        record_spending_usage(
            session,
            turn,
            response_id,
            /*model*/ None,
            usage.as_ref(),
            context,
        )
        .await,
    )
}

pub(super) async fn record_spending_usage(
    session: &Session,
    turn: &TurnContext,
    response_id: Option<&str>,
    model: Option<&str>,
    usage: Option<&TokenUsage>,
    context: TokenUsageContext,
) -> CodexResult<()> {
    if let Some(response_id) = response_id {
        session
            .record_observed_response_completed(
                turn,
                /*sampling_settings*/ None,
                response_id,
                model,
                usage,
                /*usage_metadata*/ None,
            )
            .await;
    }
    session
        .record_token_usage_info(
            turn,
            &turn.initial_settings,
            crate::client_common::SamplingUsage {
                provider: usage.cloned(),
                posting: crate::client_common::ChargePosting::Unposted,
            },
            context,
        )
        .await
}

pub(super) fn save_reconciled_checkpoint(
    runtime: &mut ExternalSession,
    generation: Option<u64>,
    successful: bool,
) -> anyhow::Result<()> {
    runtime.foreground_idle = true;
    let checkpoint = &mut runtime.checkpoint;
    let linkage = &runtime.linkage;
    let path = &runtime.checkpoint_path;
    match &runtime.runtime {
        RuntimeProcess::Claude(process) => process.commit_projection(
            generation.unwrap_or_else(|| process.completed_generation()),
            |clean, fork_point| {
                checkpoint.in_flight = !clean;
                checkpoint.fork_point = if successful { fork_point } else { None };
                linkage.save(checkpoint, path)
            },
        ),
        RuntimeProcess::Cursor(_) | RuntimeProcess::Agy(_) => {
            checkpoint.in_flight = !successful;
            checkpoint.fork_point = None;
            linkage.save(checkpoint, path)
        }
    }
}
