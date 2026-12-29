//! Cursor and Antigravity have no SEN sampling boundary inside a native run. Deliver mail
//! outside the Code Mode cell, so even an unprinted or yielded wait result cannot hide it.

use super::Checkpoint;
use super::input;
use super::input_messages;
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

fn mentions_selection(text: &str) -> bool {
    (text.contains('$') && !codex_skills::extract_tool_mentions(text).is_empty())
        || (text.contains("plugin://")
            && codex_skills::extract_tool_mentions_with_sigil(text, '@')
                .paths()
                .any(|path| codex_skills::plugin_config_name_from_path(path).is_some()))
}

fn context_matches(session: &Session, entry: &InputQueueEntry) -> bool {
    entry.additional_context.as_ref().is_none_or(|context| {
        session
            .external_runtime
            .additional_context_baseline
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .matches(context)
    })
}

fn pending_selection<'a>(session: &Session, entry: &'a InputQueueEntry) -> Option<&'a TurnInput> {
    let TurnInput::UserInput {
        content, metadata, ..
    } = &entry.input
    else {
        return None;
    };
    if !metadata.origin.is_user() || metadata.realtime_handoff_id.is_some() {
        return None;
    }
    ((entry.input.has_selections()
        || content
            .iter()
            .filter_map(ResolvedUserInput::as_text)
            .any(mentions_selection))
        && context_matches(session, entry))
    .then_some(&entry.input)
}

/// A queued message with its selected skills and capabilities loaded. Each message
/// carries only its own instructions, since later ones can stay queued.
struct LoadedSteer {
    input: TurnInput,
    text: String,
    context: super::context::PreparedContext,
}

/// Without a complete load, the message stays queued for the next prompt.
#[tracing::instrument(skip_all)]
async fn load_selection(
    session: &Arc<Session>,
    turn: &Arc<TurnContext>,
    input: &TurnInput,
    disconnected: &CancellationToken,
) -> Option<LoadedSteer> {
    let message = selection_steer(input)?;
    // Erase the type: this future is already nested deep inside a tool callback.
    let capture: BoxFuture<'_, _> = Box::pin(super::context::capture(
        session,
        Arc::clone(turn),
        std::slice::from_ref(input),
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
        Ok(LoadedSteer {
            input: input.clone(),
            text: text + STEER_LABEL + &message,
            context,
        })
    });
    result
        .inspect_err(|error| tracing::warn!(%error, "Queued selection waits for the next prompt"))
        .ok()
}

/// Render a selection the same way as a full prompt, if it is otherwise plain text.
fn selection_steer(input: &TurnInput) -> Option<String> {
    let mut input = [input.clone()];
    input::normalize_selections(&mut input);
    let [
        TurnInput::UserInput {
            content, metadata, ..
        },
    ] = &input
    else {
        return None;
    };
    if metadata.realtime_handoff_id.is_some() {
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
        agy_steer_reminder: Option<&'a str>,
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
        let mut selection = None;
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
                agy_steer_reminder,
            } => {
                body["content"]
                    .as_array()
                    .context("Missing SEN tool result content")?;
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
                let mut delivered_steer = false;
                if deferred {
                    self.notify_wait();
                    notice = Some(DEFERRED_MAIL);
                }
                // A history barrier only blocks mail. The prefix check below
                // still prevents steering past an earlier queued message.
                if self.runtime == NativeRuntime::Agy {
                    // Loading can wait for an MCP server or the user. Never hold back
                    // input ahead of the selection; it can join the next result.
                    let front = if inputs.is_empty() {
                        session
                            .active_turn
                            .lock()
                            .await
                            .as_ref()
                            .and_then(|slot| slot.task_for(turn))
                            .and_then(|task| task.pending_input.front())
                            .and_then(|entry| pending_selection(session, entry))
                            .cloned()
                    } else {
                        None
                    };
                    if let Some(input) = &front {
                        selection = load_selection(session, turn, input, disconnected).await;
                    }
                    let mut active = session.active_turn.lock().await;
                    if let Some(task) = active.as_mut().and_then(|slot| slot.task_for_mut(turn))
                        && !disconnected.is_cancelled()
                    {
                        let queue = &mut task.pending_input;
                        let mut loaded = selection.as_ref();
                        let steers = queue.take_user_steer_prefix(|entry, text| {
                            // Recheck after the asynchronous load and never skip a queued selection.
                            if !context_matches(session, entry) {
                                return false;
                            }
                            if let Some(load) = loaded.take() {
                                return load.input == entry.input && push("", &load.text);
                            }
                            text.is_some_and(|text| {
                                !mentions_selection(text) && push(STEER_LABEL, text)
                            })
                        });
                        delivered_steer = !steers.is_empty();
                        let failed = front.is_some() && steers.is_empty();
                        let next = queue
                            .front()
                            .and_then(|entry| pending_selection(session, entry))
                            .and_then(selection_steer);
                        progress.agy_steer_attempted |= !steers.is_empty();
                        inputs.extend(steers);
                        if queue.has_user_input() && (failed || next.is_none()) {
                            notice = Some(DEFERRED_INPUT);
                        } else if delivered_steer || (!deferred && !inputs.is_empty()) {
                            notice = None;
                        }
                    }
                }
                if let Some(notice) = notice {
                    push("", notice);
                } else if delivered_steer && let Some(reminder) = agy_steer_reminder {
                    push("", reminder);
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
                // Only the queue head can carry a load. Mail and Cursor have no attached
                // context; AGY already verified that the submitted map is unchanged.
                let loaded = selection.take();
                let mut inputs = vec![entry.input];
                input::normalize_selections(&mut inputs);
                ignored += input::prepare_input(&mut inputs)?;
                prepared.push((loaded, inputs));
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
            for (loaded, inputs) in prepared {
                if let Some(loaded) = loaded {
                    loaded.context.record_injections(session).await;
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
            progress.input_count = Some(session.native_input_after(usize::MAX).await?.0);
        }
        if let Delivery::Callback {
            body, disconnected, ..
        } = delivery
        {
            body["content"]
                .as_array_mut()
                .context("Missing SEN tool result content")?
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
