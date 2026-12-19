use super::ExternalMessageBridge;
use super::NativeRuntime;
use super::Session;
use super::TurnContext;
use super::native_runtime_directory;
use crate::session::INITIAL_SUBMIT_ID;
use anyhow::Context;
use codex_external_runtime::AgyOptions;
use codex_external_runtime::AgyRuntime;
use std::fs::File;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;
use tokio_util::task::AbortOnDropHandle;

pub(super) type Prewarm = AbortOnDropHandle<anyhow::Result<(Candidate, File)>>;

pub(super) struct Candidate {
    process: AgyRuntime,
    bridge: ExternalMessageBridge,
    options: AgyOptions,
}

impl Candidate {
    pub(super) fn matches_path(&self, path: &Path) -> bool {
        self.options.workspace == path.with_extension("agy-workspace")
    }
}

pub(super) fn lock_session(path: &Path) -> anyhow::Result<File> {
    std::fs::create_dir_all(path.parent().context("missing native runtime directory")?)?;
    let lock = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path.with_extension("lock"))?;
    lock.try_lock()
        .context("native session is already owned by another SEN process")?;
    Ok(lock)
}

pub(super) fn checkpoint_path(session: &Session, turn: &TurnContext) -> PathBuf {
    native_runtime_directory(turn.config.codex_home.as_path())
        .join(format!("{}.json", session.thread_id()))
}

fn options(
    bridge: &ExternalMessageBridge,
    turn: &TurnContext,
    path: Option<&Path>,
    conversation_id: Option<String>,
    system_instructions: String,
) -> anyhow::Result<AgyOptions> {
    let settings = &turn.initial_settings;
    let Some((NativeRuntime::Agy, model)) = NativeRuntime::for_model(&settings.model_info.slug)
    else {
        anyhow::bail!("not an Antigravity model");
    };
    Ok(AgyOptions {
        workspace: path.map_or_else(
            || bridge.directory().join("agy-workspace"),
            |path| path.with_extension("agy-workspace"),
        ),
        model: model.to_owned(),
        effort: settings
            .effective_reasoning_effort()
            .map(|effort| effort.to_string()),
        auto_compact_window: settings.model_info.max_context_window,
        conversation_id,
        system_instructions,
        mcp_server: bridge.agy_mcp_config(),
    })
}

#[tracing::instrument(skip_all)]
pub(crate) async fn prewarm_agy(session: &Arc<Session>) {
    let task = tokio::spawn(prepare(Arc::clone(session)));
    *session.external_runtime.agy_prewarm.lock().await = Some(AbortOnDropHandle::new(task));
}

// Publish schemas for discovery, but never bind a turn or submit a prompt here.
#[tracing::instrument(skip_all)]
async fn prepare(session: Arc<Session>) -> anyhow::Result<(Candidate, File)> {
    let turn = session
        .new_startup_prewarm_turn_with_sub_id(INITIAL_SUBMIT_ID.to_owned())
        .await;
    session.validate_agy_turn(&turn).await?;
    let path = checkpoint_path(&session, &turn);
    let lock = lock_session(&path)?;
    let conversation_id = match std::fs::read(&path) {
        Ok(bytes) => Some(serde_json::from_slice::<super::Checkpoint>(&bytes)?.session_id),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    let step = session
        .capture_speculative_step_context(Arc::clone(&turn), &CancellationToken::new())
        .await?;
    let bridge =
        ExternalMessageBridge::start(std::time::Duration::ZERO, NativeRuntime::Agy).await?;
    bridge.publish_tools(&step).await?;
    let options = options(
        &bridge,
        &turn,
        Some(&path),
        conversation_id,
        session.get_prompt_base_instructions().await.text,
    )?;
    let process = AgyRuntime::spawn(options.clone()).await?;
    Ok((
        Candidate {
            process,
            bridge,
            options,
        },
        lock,
    ))
}

impl super::RuntimeSlot {
    #[tracing::instrument(skip_all)]
    pub(super) async fn take_agy_prewarm(&self) -> Option<(Candidate, File)> {
        let mut slot = self.agy_prewarm.lock().await;
        let task = slot.as_mut()?;
        // Never wait on speculative initialization. Join before reopening the same
        // profile, keeping the handle available to shutdown if this wait is dropped.
        if !task.is_finished() {
            task.abort();
        }
        let result = task.await;
        *slot = None;
        result.ok()?.ok()
    }
}

#[tracing::instrument(skip_all)]
pub(super) async fn start(
    candidate: Option<Candidate>,
    step: &crate::session::step_context::StepContext,
    path: Option<&Path>,
    start: super::SessionStart,
    instructions: String,
) -> anyhow::Result<(ExternalMessageBridge, super::RuntimeProcess)> {
    let id = match start {
        super::SessionStart::New { .. } => None,
        super::SessionStart::Resume { id } => Some(id),
    };
    if let Some(mut warm) = candidate {
        if warm.options
            == options(
                &warm.bridge,
                &step.turn,
                path,
                id.clone(),
                instructions.clone(),
            )?
            && warm.process.is_running().unwrap_or_default()
            && warm.bridge.publish_tools(step).await.is_ok()
        {
            tracing::debug!("Reusing prewarmed Antigravity print process");
            return Ok((warm.bridge, super::RuntimeProcess::Agy(warm.process)));
        }
        warm.process.shutdown().await?;
        warm.bridge.shutdown().await?;
    }
    let bridge =
        ExternalMessageBridge::start(std::time::Duration::ZERO, NativeRuntime::Agy).await?;
    bridge.publish_tools(step).await?;
    let process = AgyRuntime::spawn(options(&bridge, &step.turn, path, id, instructions)?).await?;
    Ok((bridge, super::RuntimeProcess::Agy(process)))
}
