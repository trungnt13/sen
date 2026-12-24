use super::Checkpoint;
use super::ExternalMessageBridge;
use super::NativeRuntime;
use super::RuntimeSlot;
use super::Session;
use crate::session::step_context::StepContext;
use anyhow::Context;
use anyhow::bail;
use codex_external_runtime::AgyOptions;
use codex_external_runtime::AgyRuntime;
use std::fs::File;
use std::path::Path;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;
use tokio_util::task::AbortOnDropHandle;

pub(super) type Prewarm = AbortOnDropHandle<anyhow::Result<(PrintSession, File)>>;
pub(super) const LAUNCH_EFFORTS: &[&str] = &["low", "medium", "high", "xhigh", "max"];

pub(super) struct PrintSession {
    pub(super) process: AgyRuntime,
    pub(super) bridge: ExternalMessageBridge,
    pub(super) options: AgyOptions,
}

impl RuntimeSlot {
    #[tracing::instrument(skip_all)]
    pub(super) async fn take_agy_prewarm(&self) -> Option<(PrintSession, File)> {
        let mut slot = self.agy_prewarm.lock().await;
        let task = slot.as_mut()?;
        // Never wait on speculative startup. Keep the handle in the slot until
        // joined so cancellation cannot strand the profile lock.
        if !task.is_finished() {
            task.abort();
        }
        let result = task.await;
        *slot = None;
        result.ok()?.ok()
    }
}

#[tracing::instrument(skip_all)]
pub(crate) async fn prewarm_agy(session: &Arc<Session>) {
    let task = tokio::spawn(prepare(Arc::clone(session)));
    *session.external_runtime.agy_prewarm.lock().await = Some(AbortOnDropHandle::new(task));
}

#[tracing::instrument(skip_all)]
async fn prepare(session: Arc<Session>) -> anyhow::Result<(PrintSession, File)> {
    let turn = session
        .new_startup_prewarm_turn_with_sub_id(crate::session::INITIAL_SUBMIT_ID.to_owned())
        .await;
    session.validate_agy_turn(&turn).await?;
    let path = Checkpoint::path(&session, &turn);
    let lock = Checkpoint::lock(&path)?.context("native session is in use")?;
    let current_window = session.current_window().await.2;
    let checkpoint = Checkpoint::read(&path)?.filter(|saved| {
        saved.reset_from.is_none()
            && !saved.is_retired(&current_window)
            && NativeRuntime::for_model(&saved.model)
                .is_some_and(|(runtime, _)| runtime == NativeRuntime::Agy)
    });
    let step = session
        .capture_speculative_step_context(turn, &CancellationToken::new())
        .await?;
    let settings = &step.turn.initial_settings;
    let baseline = settings
        .effective_reasoning_effort()
        .map(|effort| effort.to_string());
    let effort = checkpoint
        .as_ref()
        .and_then(|saved| saved.retained_effort(&settings.model_info.slug, &baseline))
        .or(baseline);
    let id = checkpoint.map(|saved| saved.session_id);
    let instructions = session.get_prompt_base_instructions().await.text;
    let print = PrintSession::start(
        &step,
        Some(&path),
        id,
        instructions,
        effort,
        /*warm*/ None,
    )
    .await?;
    Ok((print, lock))
}

impl PrintSession {
    #[tracing::instrument(skip_all)]
    pub(super) async fn start(
        step: &StepContext,
        path: Option<&Path>,
        conversation_id: Option<String>,
        system_instructions: String,
        effort: Option<String>,
        warm: Option<Self>,
    ) -> anyhow::Result<Self> {
        let settings = &step.turn.initial_settings;
        let Some((NativeRuntime::Agy, model)) = NativeRuntime::for_model(&settings.model_info.slug)
        else {
            bail!("not an Antigravity model");
        };
        let options = |bridge: &ExternalMessageBridge| AgyOptions {
            workspace: path.map_or_else(
                || bridge.directory().join("agy-workspace"),
                |p| p.with_extension("agy-workspace"),
            ),
            model: model.to_owned(),
            effort: effort.clone(),
            auto_compact_window: settings.model_info.resolved_context_window(),
            conversation_id: conversation_id.clone(),
            system_instructions: system_instructions.clone(),
            mcp_server: bridge.agy_mcp_config(),
        };
        if let Some(mut warm) = warm {
            if warm.options == options(&warm.bridge)
                && warm.process.is_running().unwrap_or_default()
                && warm.bridge.publish_tools(step).await.is_ok()
            {
                return Ok(warm);
            }
            warm.process.shutdown().await?;
            warm.bridge.shutdown().await?;
        }
        let bridge =
            ExternalMessageBridge::start(std::time::Duration::ZERO, NativeRuntime::Agy).await?;
        bridge.publish_tools(step).await?;
        let options = options(&bridge);
        let process = AgyRuntime::spawn(&options).await?;
        Ok(Self {
            process,
            bridge,
            options,
        })
    }
}
