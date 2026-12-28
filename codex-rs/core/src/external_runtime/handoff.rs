use std::fs::File;
use std::sync::atomic::Ordering;

use super::Checkpoint;
use super::NativeRuntime;
use super::RuntimeLease;
use super::RuntimeProcess;
use super::Session;
use super::TurnContext;
use super::has_prior_native_input;

pub(crate) struct NativeHandoff<'a> {
    session: &'a Session,
    _ownership: Option<File>,
    pub(crate) unread: Vec<codex_history::ResponseItemEnvelope>,
}

impl NativeHandoff<'_> {
    pub(crate) fn commit(self) {
        let slot = &self.session.external_runtime;
        slot.authentication_required
            .store(/*val*/ false, Ordering::Release);
        *slot
            .additional_context_baseline
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Default::default();
    }
}

/// Quiesce native execution and retain its ownership lock until the caller finishes
/// installing the destination window. The caller must prevent new turn admission.
#[tracing::instrument(skip_all)]
pub(crate) async fn prepare_handoff<'a>(
    session: &'a Session,
    turn: &TurnContext,
) -> anyhow::Result<NativeHandoff<'a>> {
    match NativeRuntime::for_model(&turn.model_info().slug) {
        Some((NativeRuntime::Agy, _)) => {
            session.validate_agy_turn(turn).await?;
        }
        Some((runtime @ (NativeRuntime::ClaudeCode | NativeRuntime::CursorAgent), _)) => {
            anyhow::ensure!(
                turn.initial_environments.local_environment_cwd().is_some()
                    && turn.initial_environments.turn_environments().count() == 1,
                "{} requires one local workspace",
                runtime.display_name()
            );
            anyhow::ensure!(
                runtime != NativeRuntime::ClaudeCode
                    || turn
                        .model_info()
                        .resolved_context_window()
                        .is_some_and(|window| {
                            codex_external_runtime::CLAUDE_AUTO_COMPACT_RANGE.contains(&window)
                        }),
                "Invalid Claude compaction window"
            );
        }
        None => {}
    }

    let source_model = session.thread_settings_snapshot().await.model;
    let source_runtime = NativeRuntime::for_model(&source_model).map(|(runtime, _)| runtime);
    let mut lease = RuntimeLease::take(&session.external_runtime)?;
    if let Some(runtime) = &lease.runtime {
        anyhow::ensure!(runtime.foreground_idle, "Native turn has not drained");
        runtime.checkpoint.validate_version()?;
        if let RuntimeProcess::Claude(process) = &runtime.runtime {
            anyhow::ensure!(
                !process.has_background_work() && !process.has_unprojected_activity(),
                "Claude still has pending work; keeping the current window"
            );
        }
    }

    let listener = session
        .external_runtime
        .continuation_listener
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take();
    if let Some(listener) = listener {
        listener.abort();
        let _ = listener.await;
    }

    let path = Checkpoint::path(session, turn);
    let live_through = lease
        .runtime
        .as_ref()
        .map(|runtime| runtime.checkpoint.mail_through);
    let ownership = if let Some(mut runtime) = lease.runtime.take() {
        let stopped = runtime.runtime.shutdown().await;
        let drained = runtime.bridge.shutdown().await;
        stopped.and(drained)?;
        runtime._lock
    } else if let Some((mut warm, lock)) = session.external_runtime.take_agy_prewarm().await {
        let stopped = warm.process.shutdown().await;
        let drained = warm.bridge.shutdown().await;
        stopped.and(drained)?;
        Some(lock)
    } else {
        Checkpoint::lock(&path)?
    };
    if ownership.is_none() {
        super::warn_shared_session(session, turn).await;
    }

    let window = session.current_window().await.2;
    let history = session.shared_history_items().await;
    let mut through = crate::context_manager::sampled_through(&history);
    if let Some(mut checkpoint) =
        Checkpoint::read(&path)?.filter(|saved| !saved.is_retired(&window))
    {
        if let Some(runtime) = source_runtime {
            anyhow::ensure!(
                NativeRuntime::for_model(&checkpoint.model)
                    .is_some_and(|(saved, _)| saved == runtime),
                "saved native linkage belongs to a different runtime"
            );
            checkpoint.validate_version()?;
        }
        through = checkpoint.mail_through;
        if checkpoint.retired_in.is_none() {
            checkpoint.retired_in = Some(window);
            checkpoint.save(&path)?;
        }
    } else if source_runtime.is_some() && !turn.config.ephemeral {
        let inherited = super::portable::inherited_prefix(&history)?.len();
        anyhow::ensure!(
            !has_prior_native_input(history.iter().skip(inherited))?,
            "Native checkpoint could not be confirmed; keeping the current window"
        );
    }

    Ok(NativeHandoff {
        session,
        _ownership: ownership,
        unread: super::messages::unread_mail(&history, live_through.unwrap_or(through))
            .map(|(_, item)| item.clone())
            .collect(),
    })
}
