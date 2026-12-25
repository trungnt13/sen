//! Cursor and Antigravity have no ASM sampling boundary inside a native run. Deliver mail
//! outside the Code Mode cell, so even an unprinted or yielded wait result cannot hide it.

use super::Checkpoint;
use super::input;
use super::input_messages;
use super::materialize_native_inputs;
use crate::session::InputQueueEntry;
use crate::session::TurnInput;
use crate::session::session::Session;
use crate::session::turn_context::TurnContext;
use crate::session::turn_recording::record_pending_input;
use anyhow::Context;
use anyhow::ensure;
use codex_protocol::items::TurnItem;
use codex_protocol::items::UserMessageItem;
use codex_protocol::openai_models::NativeRuntime;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::WarningEvent;
use codex_user_input::ResolvedUserInput;
use futures::future::BoxFuture;
use serde_json::Value;
use serde_json::json;
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

const DEFERRED_INPUT: &str =
    "User input is queued. End this response to receive it in order; do not start another wait.";
const DEFERRED_MAIL: &str =
    "SEN mail remains queued. End this response to receive it in order; do not start another wait.";
const NO_NATIVE_MAIL: &str = "No mail is available for this callback. End the current response to receive any deferred input; do not wait again for it.";
const CURSOR_MAIL_MARKER_BYTES: u64 = r#","mailBatch":true"#.len() as u64;

const STEER_LABEL: &str = "User steering from SEN:\n";

/// A queued message with its selected skills and capabilities loaded. Each message
/// carries only its own instructions, since later ones can stay queued.
struct LoadedSteer {
    input: TurnInput,
    text: String,
    context: super::context::PreparedContext,
}

/// Load messages in queue order. Without a complete load, a message and those after
/// it stay queued for the next prompt.
#[tracing::instrument(skip_all)]
async fn load_selections(
    session: &Arc<Session>,
    turn: &Arc<TurnContext>,
    disconnected: &CancellationToken,
) -> VecDeque<LoadedSteer> {
    let mut loaded = VecDeque::new();
    for entry in session.queued_selections(turn).await {
        let Some(message) = selection_steer(&entry) else {
            break;
        };
        // Erase the type: this future is already nested deep inside a tool callback.
        let capture: BoxFuture<'_, _> = Box::pin(super::context::capture(
            session,
            Arc::clone(turn),
            std::slice::from_ref(&entry.input),
            /*restored_role*/ None,
            disconnected,
        ));
        let result = capture.await.and_then(|context| {
            let mut text = String::new();
            for instructions in input_messages(&context.injections)? {
                let instructions = instructions
                    .as_str()
                    .context("Selected instructions are not plain text")?;
                text.push_str(instructions);
                text.push_str("\n\n");
            }
            Ok((context, text + STEER_LABEL + &message))
        });
        match result {
            Ok((context, text)) => loaded.push_back(LoadedSteer {
                input: entry.input,
                text,
                context,
            }),
            Err(error) => {
                tracing::warn!(%error, "Queued selections wait for the next prompt");
                break;
            }
        }
    }
    loaded
}

/// Render a selection the same way as a full prompt, if it is otherwise plain text.
fn selection_steer(entry: &InputQueueEntry) -> Option<String> {
    let mut input = [entry.input.clone()];
    input::normalize_selections(&mut input);
    let [
        TurnInput::UserInput {
            content, metadata, ..
        },
    ] = &input
    else {
        return None;
    };
    if entry.additional_context.is_some() || metadata.realtime_handoff_id.is_some() {
        return None;
    }
    let parts = content.iter().map(ResolvedUserInput::as_text);
    Some(parts.collect::<Option<Vec<_>>>()?.join("\n"))
}

pub(crate) struct NativeMailbox {
    runtime: NativeRuntime,
    woken: AtomicBool,
    progress: Mutex<Progress>,
    pub(super) requests: Mutex<super::cursor::RequestUsage>,
}

pub(super) enum Delivery<'a> {
    Steer {
        order: u64,
        confirmed: bool,
    },
    Callback {
        body: &'a mut Value,
        remaining: u64,
        disconnected: &'a CancellationToken,
        woke: bool,
    },
}

struct Progress {
    steer_uncertain: bool,
    agy_steer_attempted: bool,
    /// Messages recorded for the runtime; unset while a batch is being recorded.
    input_count: Option<usize>,
    batches: u64,
}

impl NativeMailbox {
    pub(super) fn new(runtime: NativeRuntime) -> Self {
        Self {
            runtime,
            woken: AtomicBool::new(false),
            requests: Mutex::default(),
            progress: Mutex::new(Progress {
                input_count: None,
                steer_uncertain: false,
                agy_steer_attempted: false,
                batches: 0,
            }),
        }
    }

    pub(crate) fn notify_wait(&self) {
        self.woken.store(true, Ordering::Release);
    }

    pub(super) fn take_wake(&self) -> bool {
        self.woken.swap(false, Ordering::AcqRel)
    }

    #[tracing::instrument(skip_all)]
    pub(super) async fn append(
        &self,
        session: &Arc<Session>,
        turn: &Arc<TurnContext>,
        mut delivery: Delivery<'_>,
    ) -> anyhow::Result<()> {
        let mut progress = self.progress.lock().await;
        ensure!(
            progress.batches == 0 || progress.input_count.is_some(),
            "Native mailbox delivery is uncertain"
        );
        let mut blocks = Vec::new();
        let mut selections = VecDeque::new();
        let pending = match &mut delivery {
            Delivery::Steer { order, confirmed } => {
                let entry = session
                    .active_turn
                    .lock()
                    .await
                    .as_mut()
                    .and_then(|slot| slot.task_for_mut(turn))
                    .context("Native mailbox turn has stopped")?
                    .pending_input
                    .take_text_steer(*order)
                    .context("Cursor steer no longer owns the queue head")?;
                if !*confirmed {
                    progress.steer_uncertain = true;
                    let TurnInput::UserInput {
                        content,
                        client_id,
                        metadata,
                    } = entry.input
                    else {
                        unreachable!("Cursor only steers plain user input");
                    };
                    // Preserve it in the transcript, not the native prompt history.
                    let content = content
                        .iter()
                        .map(codex_user_input::ResolvedUserInput::to_user_input)
                        .collect::<Vec<_>>();
                    let mut item = UserMessageItem::new(&content);
                    item.client_id = client_id;
                    let item = TurnItem::UserMessage(item);
                    session.emit_turn_item_started(turn, &item).await;
                    session
                        .emit_turn_item_completed_with_metadata(
                            turn,
                            item,
                            /*content_token_count*/ None,
                            Some(&metadata.extension_data),
                            /*rendering*/ None,
                        )
                        .await;
                    session.send_event(turn, EventMsg::Warning(WarningEvent {
                        message: "Cursor did not confirm delivery of your steer. SEN did not resend it.".to_owned(),
                    })).await;
                    return Ok(());
                }
                vec![entry]
            }
            Delivery::Callback {
                body,
                remaining,
                disconnected,
                woke,
            } => {
                body["content"]
                    .as_array()
                    .context("Missing ASM tool result content")?;
                if self.runtime == NativeRuntime::CursorAgent {
                    let Some(left) = remaining.checked_sub(CURSOR_MAIL_MARKER_BYTES) else {
                        self.notify_wait();
                        return Ok(());
                    };
                    *remaining = left;
                }
                // Charge the encoded block and its array separator before dequeuing.
                let mut push = |label: &str, text: &str| {
                    if text.len() as u64 >= *remaining {
                        return false;
                    }
                    let block = json!({"type":"text","text":format!("{label}{text}")});
                    let Some(left) = remaining.checked_sub(block.to_string().len() as u64 + 1)
                    else {
                        return false;
                    };
                    if disconnected.is_cancelled() {
                        return false;
                    }
                    *remaining = left;
                    blocks.push(block);
                    true
                };
                let (mut inputs, deferred) = if *woke {
                    session
                        .take_current_turn_mail(turn, disconnected, |item| {
                            // Encrypted mail is consumed with the usual warning, not rendered.
                            let Ok(messages) = input_messages([item]) else {
                                return true;
                            };
                            matches!(messages.as_slice(), [Value::String(text)] if push("", text))
                        })
                        .await
                        .inspect_err(|_| self.notify_wait())?
                } else {
                    (Vec::new(), false)
                };
                let mut notice = (*woke && inputs.is_empty()).then_some(NO_NATIVE_MAIL);
                if deferred {
                    self.notify_wait();
                    notice = Some(DEFERRED_MAIL);
                } else if self.runtime == NativeRuntime::Agy {
                    selections = load_selections(session, turn, disconnected).await;
                    let mut active = session.active_turn.lock().await;
                    if let Some(task) = active.as_mut().and_then(|slot| slot.task_for_mut(turn))
                        && !disconnected.is_cancelled()
                    {
                        let queue = &mut task.pending_input;
                        let mut loaded = selections.iter();
                        let steers = queue.take_user_steer_prefix(|entry, text| match text {
                            Some(text) => push(STEER_LABEL, text),
                            None => loaded.next().is_some_and(|load| {
                                load.input == entry.input && push("", &load.text)
                            }),
                        });
                        progress.agy_steer_attempted |= !steers.is_empty();
                        inputs.extend(steers);
                        if queue.has_user_input() {
                            notice = Some(DEFERRED_INPUT);
                        } else if !inputs.is_empty() {
                            notice = None;
                        }
                    }
                }
                if let Some(notice) = notice {
                    push("", notice);
                }
                inputs
            }
        };
        let has_batch = !pending.is_empty();
        if has_batch {
            if matches!(delivery, Delivery::Callback { .. }) {
                progress.batches += 1;
            }
            progress.input_count = None;
            let mut ignored = 0;
            let mut prepared = Vec::with_capacity(pending.len());
            for entry in pending {
                let selection = entry.input.has_selections();
                let selection = selection.then(|| selections.pop_front()).flatten();
                let mut inputs = materialize_native_inputs(session, turn, vec![entry]);
                input::normalize_selections(&mut inputs);
                ignored += input::prepare_input(&mut inputs)?;
                prepared.push((selection, inputs));
            }
            if ignored > 0 {
                session
                    .send_event(
                        turn,
                        EventMsg::Warning(WarningEvent {
                            message:
                                "Encrypted SEN input was ignored; the user prompt is preserved."
                                    .to_owned(),
                        }),
                    )
                    .await;
            }
            for (selection, inputs) in prepared {
                if let Some(selection) = selection {
                    selection.context.record_injections(session).await;
                }
                for input in inputs {
                    record_pending_input(
                        session,
                        turn,
                        &turn.initial_settings.model_info,
                        input,
                        codex_thread_store::PersistContext::TurnStart,
                    )
                    .await?;
                }
            }
            session.flush_rollout().await?;
            let messages = input_messages(session.clone_history().await.raw_items())?;
            progress.input_count = Some(messages.len());
        }
        if let Delivery::Callback {
            body, disconnected, ..
        } = delivery
        {
            body["content"]
                .as_array_mut()
                .context("Missing ASM tool result content")?
                .extend(blocks);
            if self.runtime == NativeRuntime::CursorAgent && has_batch {
                body["mailBatch"] = json!(true);
            }
            // Recording can outlive the HTTP request. Keep the steer in history
            // without replaying it on the next prompt.
            if self.runtime == NativeRuntime::Agy && disconnected.is_cancelled() {
                drop(progress);
                self.warn_unconfirmed_agy_steer(session, turn).await;
            }
        }
        Ok(())
    }

    pub(super) async fn confirm(
        &self,
        result: &Value,
        checkpoint: &mut Checkpoint,
    ) -> anyhow::Result<bool> {
        let progress = self.progress.lock().await;
        if self.runtime == NativeRuntime::CursorAgent {
            ensure!(
                result["receivedMailBatches"].as_u64().unwrap_or_default() == progress.batches,
                "Cursor SDK did not receive all mailbox results; start a new chat and check saved history"
            );
        }
        if self.runtime == NativeRuntime::Agy {
            ensure!(
                progress.batches == 0 || progress.input_count.is_some(),
                "Antigravity callback input could not be recorded. SEN did not resend it."
            );
        }
        if let Some(input_count) = progress.input_count {
            // AGY has no acknowledgement. Never resend input reserved for a callback.
            checkpoint.input_count = input_count;
        }
        Ok(!progress.steer_uncertain)
    }

    #[tracing::instrument(skip_all)]
    pub(super) async fn warn_unconfirmed_agy_steer(&self, session: &Session, turn: &TurnContext) {
        if std::mem::take(&mut self.progress.lock().await.agy_steer_attempted) {
            session
                .send_event(
                    turn,
                    EventMsg::Warning(WarningEvent {
                        message: "SEN could not verify whether Antigravity received your steer. SEN did not resend it."
                            .to_owned(),
                    }),
                )
                .await;
        }
    }
}
