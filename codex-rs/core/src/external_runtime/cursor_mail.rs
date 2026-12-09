//! Cursor and Antigravity have no ASM sampling boundary inside a native run. Deliver mail
//! outside the Code Mode cell, so even an unprinted or yielded wait result cannot hide it.

use super::Checkpoint;
use super::input;
use super::input_messages;
use super::input_prefix;
use super::materialize_native_inputs;
use crate::hook_runtime::record_pending_input;
use crate::session::TurnInput;
use crate::session::session::Session;
use crate::session::turn_context::TurnContext;
use anyhow::Context;
use anyhow::ensure;
use codex_protocol::items::TurnItem;
use codex_protocol::items::UserMessageItem;
use codex_protocol::openai_models::NativeRuntime;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::WarningEvent;
use serde_json::Value;
use serde_json::json;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use tokio::sync::Mutex;

pub(crate) struct NativeMailbox {
    runtime: NativeRuntime,
    woken: AtomicBool,
    progress: Mutex<Progress>,
}

pub(super) enum Delivery<'a> {
    Mail(&'a mut Value),
    Steer { order: u64, confirmed: bool },
}

struct Progress {
    steer_uncertain: bool,
    input_count: usize,
    input_prefix: Option<String>,
    batches: u64,
}

impl NativeMailbox {
    pub(super) fn new(runtime: NativeRuntime, input_count: usize) -> Self {
        Self {
            runtime,
            woken: AtomicBool::new(false),
            progress: Mutex::new(Progress {
                input_count,
                steer_uncertain: false,
                input_prefix: None,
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
        let state = session
            .input_queue
            .turn_state_for_sub_id(&session.active_turn, &turn.sub_id)
            .await
            .context("Native mailbox turn has stopped")?;
        let mut progress = self.progress.lock().await;
        ensure!(
            progress.batches == 0 || progress.input_prefix.is_some(),
            "Native mailbox delivery is uncertain"
        );
        let start = progress.input_count;
        let pending = match delivery {
            Delivery::Steer { order, confirmed } => {
                let entry = state
                    .lock()
                    .await
                    .pending_input
                    .take_text_steer(order)
                    .context("Cursor steer no longer owns the queue head")?;
                if !confirmed {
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
                        )
                        .await;
                    session.send_event(turn, EventMsg::Warning(WarningEvent {
                        message: "Cursor did not confirm delivery of your steer. SEN did not resend it.".to_owned(),
                    })).await;
                    return Ok(());
                }
                vec![entry]
            }
            Delivery::Mail(_) => session.input_queue.take_current_turn_mail(&state).await,
        };
        if let Delivery::Mail(body) = &mut delivery {
            if pending.is_empty() {
                body["content"].as_array_mut().context("Missing ASM tool result content")?.push(json!({"type":"text","text":"No mail is available for this callback. End the current response to receive any deferred input; do not wait again for it."}));
                return Ok(());
            }
            progress.batches += 1;
        }
        progress.input_prefix = None;
        let mut pending = materialize_native_inputs(session, turn, pending);
        if input::prepare_input(&mut pending)? > 0 {
            session
                .send_event(
                    turn,
                    EventMsg::Warning(WarningEvent {
                        message: "Encrypted SEN input was ignored; the user prompt is preserved."
                            .to_owned(),
                    }),
                )
                .await;
        }
        for entry in pending {
            record_pending_input(
                session,
                turn,
                &turn.initial_settings.model_info,
                entry,
                Vec::new(),
                codex_thread_store::PersistContext::TurnStart,
            )
            .await?;
        }
        session.flush_rollout().await?;
        let messages = input_messages(session.clone_history().await.raw_items())?;
        if let Delivery::Mail(body) = delivery {
            let content = body["content"]
                .as_array_mut()
                .context("Missing ASM tool result content")?;
            for message in messages
                .get(start..)
                .context("Native mailbox input history changed")?
            {
                let text = message
                    .as_str()
                    .context("Native mailbox requires text input")?;
                content.push(json!({"type":"text","text":text}));
            }
            if self.runtime == NativeRuntime::CursorAgent {
                body["mailBatch"] = json!(true);
            }
        }
        progress.input_count = messages.len();
        progress.input_prefix = Some(input_prefix(&messages)?);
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
        if let Some(prefix) = &progress.input_prefix {
            checkpoint.input_count = progress.input_count;
            if self.runtime == NativeRuntime::CursorAgent {
                checkpoint.input_prefix.clone_from(prefix);
            }
        }
        Ok(!progress.steer_uncertain)
    }
}
