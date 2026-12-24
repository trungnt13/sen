use super::state::Checkpoint;
use anyhow::Context;
use codex_external_runtime::CursorResume;
use codex_protocol::ContextWindowId;
use codex_protocol::ThreadId;
use codex_protocol::error::CodexErr;
use std::fs;
use std::path::Path;
use std::path::PathBuf;

pub(super) const RESUME_STATE_UNAVAILABLE: &str = "Cursor couldn't resume this chat because its saved session state is unavailable. Start a new chat. Your saved history is still readable.";

pub(crate) fn admit(
    codex_home: &Path,
    thread_id: ThreadId,
    model: &str,
    provider_window: Option<&ContextWindowId>,
    allow_unstarted: bool,
) -> Result<(), CodexErr> {
    let invalid = |message: &str| CodexErr::InvalidRequest(message.to_owned());
    let path = super::native_runtime_directory(codex_home).join(format!("{thread_id}.json"));
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if allow_unstarted && error.kind() == std::io::ErrorKind::NotFound => {
            // A saved Side or new provider window may have no native prompt yet.
            return Ok(());
        }
        Err(_) => return Err(invalid(RESUME_STATE_UNAVAILABLE)),
    };
    let checkpoint: Checkpoint =
        serde_json::from_slice(&bytes).map_err(|_| invalid(RESUME_STATE_UNAVAILABLE))?;
    if provider_window.is_some_and(|window| checkpoint.is_retired(window)) {
        return if allow_unstarted {
            Ok(())
        } else {
            Err(invalid(RESUME_STATE_UNAVAILABLE))
        };
    }
    if checkpoint.model != model {
        return Err(invalid(
            "Cursor chats resume with their saved model; start a fresh thread to change models.",
        ));
    }
    checkpoint
        .validate_version()
        .map_err(|error| invalid(&error.to_string()))?;
    reference(&checkpoint)
        .and_then(|_| check_directory(&store_directory(&path)))
        .map_err(|error| invalid(&error.to_string()))
}

pub(super) fn reference(checkpoint: &Checkpoint) -> anyhow::Result<CursorResume> {
    anyhow::ensure!(
        !checkpoint.session_id.is_empty() && !checkpoint.session_id.starts_with("bc-"),
        RESUME_STATE_UNAVAILABLE
    );
    if checkpoint.in_flight {
        return Ok(CursorResume::Retry {
            agent_id: checkpoint.session_id.clone(),
        });
    }
    let blob_id = checkpoint
        .cursor_checkpoint
        .as_ref()
        .filter(|id| !id.is_empty())
        .context(RESUME_STATE_UNAVAILABLE)?;
    Ok(CursorResume::Clean {
        agent_id: checkpoint.session_id.clone(),
        checkpoint: blob_id.clone(),
    })
}

pub(super) fn store_directory(checkpoint_path: &Path) -> PathBuf {
    // Match the native thread-deletion sweep without storing a configurable path.
    checkpoint_path.with_extension("cursor-store")
}

pub(super) fn create_directory(path: &Path) -> anyhow::Result<()> {
    let builder = fs::DirBuilder::new();
    #[cfg(unix)]
    let builder = {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = builder;
        builder.mode(0o700);
        builder
    };
    match builder.create(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => check_directory(path),
        Err(error) => Err(error).context("could not create private Cursor checkpoint directory"),
    }
}

pub(super) fn check_directory(path: &Path) -> anyhow::Result<()> {
    let metadata = fs::symlink_metadata(path).context(RESUME_STATE_UNAVAILABLE)?;
    anyhow::ensure!(metadata.is_dir(), RESUME_STATE_UNAVAILABLE);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        anyhow::ensure!(
            metadata.permissions().mode() & 0o077 == 0,
            "Cursor checkpoint directory is not private; refusing to open it"
        );
    }
    Ok(())
}
