//! Worker results that SEN has accepted but has not yet handed to AGY.
use std::io::Write;
use std::path::Path;
use std::path::PathBuf;

use codex_protocol::ResponseItemId;
use codex_protocol::openai_models::NativeRuntime;

use crate::PendingAgentMessage;
use crate::session::session::Session;
use crate::session::turn_context::TurnContext;

fn path(home: &Path, session: &Session) -> PathBuf {
    super::native_runtime_directory(home).join(format!("{}.agy-mail.v1.json", session.thread_id()))
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
pub(super) struct Mailbox {
    pub(super) messages: Vec<PendingAgentMessage>,
    pub(super) offered: Vec<ResponseItemId>,
}

fn read(path: &Path) -> anyhow::Result<Mailbox> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Mailbox::default()),
        Err(err) => Err(err.into()),
    }
}

fn save(path: &Path, mail: &Mailbox) -> anyhow::Result<()> {
    let dir = path
        .parent()
        .expect("native mailbox has a parent directory");
    std::fs::create_dir_all(dir)?;
    let mut file = tempfile::Builder::new()
        .prefix(&format!(
            "{}.",
            path.file_name().unwrap_or_default().to_string_lossy()
        ))
        .tempfile_in(dir)?;
    file.write_all(&serde_json::to_vec(mail)?)?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    #[cfg(unix)]
    std::fs::File::open(dir)?.sync_all()?;
    Ok(())
}

pub(crate) async fn enqueue(
    session: &Session,
    result: PendingAgentMessage,
    options: codex_protocol::turn_input::TurnStartOptions,
) -> anyhow::Result<()> {
    if !result.is_terminal_result() || result.trigger_turn || result.id.is_none() {
        session
            .input_queue
            .enqueue_mailbox_communication(result, options)
            .await;
        return Ok(());
    }
    let (config, model) = session.config_and_model().await;
    if !matches!(
        NativeRuntime::for_model(&model),
        Some((NativeRuntime::Agy, _))
    ) {
        session
            .input_queue
            .enqueue_mailbox_communication(result, options)
            .await;
        return Ok(());
    }
    let path = path(config.codex_home.as_path(), session);
    let mut local = session.external_runtime.agy_mail.lock().await;
    if !local.messages.iter().any(|entry| entry.id == result.id) {
        local.messages.push(result.clone());
    }
    let persisted = if session.live_thread().is_some() {
        read(&path).and_then(|saved| save(&path, &merge(&local, saved)))
    } else {
        Ok(())
    };
    // A wait cannot offer a staged result before it enters the live wake queue.
    session
        .input_queue
        .enqueue_mailbox_communication(result, options)
        .await;
    persisted
}

pub(super) async fn snapshot(session: &Session) -> anyhow::Result<Mailbox> {
    let (config, _) = session.config_and_model().await;
    let local = session.external_runtime.agy_mail.lock().await;
    let saved = if session.live_thread().is_some() {
        read(&path(config.codex_home.as_path(), session))?
    } else {
        Mailbox::default()
    };
    Ok(merge(&local, saved))
}

pub(super) async fn pending(session: &Session) -> anyhow::Result<Vec<PendingAgentMessage>> {
    let mut mail = snapshot(session).await?;
    mail.messages.retain(|message| {
        message
            .id
            .as_ref()
            .is_some_and(|id| !mail.offered.contains(id))
    });
    Ok(mail.messages)
}

// Persist the offer before transport. A restart cannot prove an offered result was unread.
pub(super) async fn reserve(session: &Session, ids: &[ResponseItemId]) -> anyhow::Result<()> {
    if ids.is_empty() {
        return Ok(());
    }
    let (config, _) = session.config_and_model().await;
    let mut local = session.external_runtime.agy_mail.lock().await;
    if session.live_thread().is_some() {
        let path = path(config.codex_home.as_path(), session);
        let mut saved = merge(&local, read(&path)?);
        saved.offered.extend_from_slice(ids);
        save(&path, &saved)?;
    } else {
        local.offered.extend_from_slice(ids);
    }
    // The durable copy stays recoverable; the next wait must not wake for this offer.
    session.input_queue.remove_agent_results(ids).await;
    Ok(())
}

pub(super) async fn release_unsent(
    session: &Session,
    ids: &[ResponseItemId],
) -> anyhow::Result<()> {
    if ids.is_empty() {
        return Ok(());
    }
    let (config, _) = session.config_and_model().await;
    let mut local = session.external_runtime.agy_mail.lock().await;
    if session.live_thread().is_some() {
        let path = path(config.codex_home.as_path(), session);
        let mut saved = read(&path)?;
        saved.offered.retain(|id| !ids.contains(id));
        save(&path, &saved)?;
    } else {
        local.offered.retain(|id| !ids.contains(id));
    }
    Ok(())
}

fn merge(local: &Mailbox, mut saved: Mailbox) -> Mailbox {
    for original in &local.messages {
        if let Some(message) = saved
            .messages
            .iter_mut()
            .find(|saved| saved.id == original.id)
        {
            *message = original.clone();
        } else {
            saved.messages.push(original.clone());
        }
    }
    saved.offered.extend_from_slice(&local.offered);
    saved
}

pub(super) async fn archive_offers(
    session: &Session,
    turn: &TurnContext,
    offered: &[ResponseItemId],
) -> anyhow::Result<usize> {
    if offered.is_empty() {
        return Ok(0);
    }
    let mut local = session.external_runtime.agy_mail.lock().await;
    let path = path(turn.config.codex_home.as_path(), session);
    let persisted = if session.live_thread().is_some() {
        read(&path)?
    } else {
        Mailbox::default()
    };
    let mut mail = merge(&local, persisted);
    let history = session.clone_history().await;
    let mut recorded = 0;
    for message in &mail.messages {
        if let Some(id) = &message.id
            && offered.contains(id)
            && !history.raw_items().any(|item| item.id() == Some(id))
        {
            session
                .record_inter_agent_communication(
                    turn,
                    &turn.initial_settings.model_info,
                    message.clone(),
                )
                .await;
            recorded += 1;
        }
    }
    session.flush_rollout().await?;
    let was_offered =
        |message: &PendingAgentMessage| message.id.as_ref().is_some_and(|id| offered.contains(id));
    mail.messages.retain(|message| !was_offered(message));
    mail.offered.retain(|id| !offered.contains(id));
    if session.live_thread().is_some() {
        save(&path, &mail)?;
    }
    local.messages.retain(|message| !was_offered(message));
    local.offered.retain(|id| !offered.contains(id));
    session.input_queue.remove_agent_results(offered).await;
    Ok(recorded)
}
