use std::sync::Arc;

use super::RegularTask;
use super::SessionTask;
use super::SessionTaskResult;
use super::emit_compact_metric;
use crate::context::ContextualUserFragment;
use crate::context::TokenBudgetReminder;
use crate::session::TurnInput;
use crate::session::note_status::SavingNote;
use crate::session::session::Session;
use crate::session::turn::McpStartupRequirements;
use crate::session::turn_context::TurnContext;
use crate::state::TaskKind;
use codex_history::ContextTransitionActor;
use codex_model_provider::RemoteCompactionSupport;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::WarningEvent;
use tokio_util::sync::CancellationToken;

#[derive(Clone, Copy, Default)]
pub(crate) struct CompactTask;

impl SessionTask for CompactTask {
    fn kind(&self) -> TaskKind {
        TaskKind::Compact
    }

    fn span_name(&self) -> &'static str {
        "session_task.compact"
    }

    async fn run(
        self,
        session: Arc<Session>,
        ctx: Arc<TurnContext>,
        _input: Vec<TurnInput>,
        cancellation_token: CancellationToken,
    ) -> SessionTaskResult {
        let _profile_guard = ctx.turn_timing_state.begin_compaction();
        let _compaction_span = tracing::trace_span!(
            "codex.compaction",
            codex.turn.phase = "compaction",
            conversation.id = %session.thread_id,
            turn.id = %ctx.sub_id,
        );
        // Preparation errors must reach the task runner, which reports them to the client.
        session.check_rollout_budget()?;
        let step_context = session
            .capture_step_context(Arc::clone(&ctx), &cancellation_token)
            .await?;
        if step_context.token_budget.is_some() {
            if ctx.local_notes_available(&step_context.settings.model_info)
                && session.note_status().await.needs_save()
                && session
                    .has_room_to_save(
                        &ctx,
                        &step_context.settings.model_info,
                        /*pending_tokens*/ 0,
                    )
                    .await
            {
                let window = session.current_window().await.2;
                let request = TokenBudgetReminder::from_message(format!(
                    "The user asked for a fresh context window. {} Do this now, as your only action: record the goal, decisions, progress, evidence pointers and next steps. Then end your reply. SEN opens the window; do not call new_context.",
                    session.note_status().await.describe()
                ));
                session
                    .record_conversation_items(
                        &ctx,
                        &step_context.settings.model_info,
                        &[ContextualUserFragment::into(request)],
                    )
                    .await;
                ctx.extension_data.insert(SavingNote::default());
                RegularTask::sample(
                    Arc::clone(&session),
                    Arc::clone(&ctx),
                    Vec::new(),
                    McpStartupRequirements::default(),
                    /*prewarmed_client_session*/ None,
                    cancellation_token.clone(),
                )
                .await?;
                ctx.extension_data.remove::<SavingNote>();
                if cancellation_token.is_cancelled() || session.current_window().await.2 != window {
                    return Ok(None);
                }
                if session.note_status().await.needs_save() {
                    session
                        .send_event(
                            &ctx,
                            EventMsg::Warning(WarningEvent {
                                message: "Context was not reset because no note was saved. The current window was kept. Try /compact again.".to_string(),
                            }),
                        )
                        .await;
                    return Ok(None);
                }
            }
            crate::compact_token_budget::run_context_reset(
                &session,
                &step_context,
                ContextTransitionActor::Manual,
            )
            .await?;
            return Ok(None);
        }
        let world_state = Arc::new(
            session
                .build_world_state_for_step(&step_context, /*new_window*/ true)
                .await?,
        );
        let result = match session.remote_compaction(&ctx, &step_context.settings.model_info.slug) {
            RemoteCompactionSupport::V2 => {
                emit_compact_metric(
                    &session.services.session_telemetry,
                    "remote_v2",
                    /*manual*/ true,
                );
                crate::compact_remote_v2::run_remote_compact_task(
                    session.clone(),
                    step_context,
                    world_state,
                )
                .await
            }
            RemoteCompactionSupport::Unsupported => {
                emit_compact_metric(
                    &session.services.session_telemetry,
                    "local",
                    /*manual*/ true,
                );
                crate::compact::run_compact_task(session.clone(), step_context, world_state).await
            }
        };
        if let Err(err) = result {
            if super::ends_turn_as_interrupted(&err) {
                return Err(err);
            }
            let error = err.to_codex_protocol_error();
            if error.is_usage_limit() {
                // Compaction already emitted the error; notify extensions without emitting it twice.
                session
                    .emit_turn_error_lifecycle(ctx.as_ref(), error, err.details())
                    .await;
            }
        }
        Ok(None)
    }
}
