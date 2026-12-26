//! Desktop wait combines local thread watches and any remote Desktop results.
use super::desktop_thread_message::DelegationSource;
use super::desktop_thread_message::ThreadToolIntent;
use super::desktop_thread_message::ThreadToolTarget;
use super::desktop_thread_message::ToolHistory;
use super::desktop_thread_message::read_saved_thread;
use super::desktop_thread_reads::ForwardError;
use super::desktop_thread_reads::READ_TIMEOUT;
use super::desktop_thread_reads::forward;
use super::desktop_thread_reads::items;
use super::desktop_thread_reads::text_result;
use super::desktop_thread_reads::turns;
use super::thread_processor::ThreadRequestProcessor;
use crate::outgoing_message::ThreadScopedOutgoingMessageSender;
use crate::thread_tool_output::READ_ITEMS_PER_TURN;
use crate::thread_tool_output::wait_snapshot;
use anyhow::Result;
use anyhow::bail;
use anyhow::ensure;
use codex_app_server_protocol::DynamicToolCallParams;
use codex_app_server_protocol::Thread;
use codex_app_server_protocol::ThreadHistoryMode;
use codex_app_server_protocol::ThreadItemEntry;
use codex_app_server_protocol::Turn;
use codex_app_server_protocol::TurnItemsView;
use codex_core::CodexThread;
use codex_protocol::ThreadId;
use codex_protocol::dynamic_tools::DynamicToolCallResult;
use serde::Deserialize;
use serde_json::Value;
use serde_json::json;
use std::collections::HashSet;
use std::time::Duration;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

pub(super) const MAX_WAIT: u64 = 120_000;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Wait {
    targets: Vec<Value>,
    timeout_ms: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WaitTarget {
    thread_id: String,
    host_id: Option<String>,
    after_cursor: Option<String>,
}

async fn snapshot(
    owner: &ThreadRequestProcessor,
    id: ThreadId,
    initially_saved: bool,
) -> Result<(Thread, Option<Turn>, Vec<ThreadItemEntry>)> {
    let thread = owner
        .read_thread_view(id, /*include_turns*/ false)
        .await
        .map_err(super::thread_processor::thread_read_view_error)
        .map_err(|error| anyhow::anyhow!(error.message))?;
    if !initially_saved && read_saved_thread(owner, id).await?.is_none() {
        return Ok((thread, None, Vec::new()));
    }
    let turn = turns(
        owner,
        id,
        /*cursor*/ None,
        /*limit*/ 1,
        TurnItemsView::Summary,
    )
    .await?
    .data
    .into_iter()
    .next();
    let entries = match &turn {
        Some(turn) if thread.history_mode == ThreadHistoryMode::Paginated => {
            items(
                owner,
                id,
                &turn.id,
                /*cursor*/ None,
                READ_ITEMS_PER_TURN,
            )
            .await?
            .data
        }
        Some(turn) => turn
            .items
            .iter()
            .rev()
            .map(|item| ThreadItemEntry {
                turn_id: turn.id.clone(),
                output_deferred: false,
                started_at_ms: item.started_at_ms,
                completed_at_ms: item.completed_at_ms,
                item: item.clone(),
            })
            .collect(),
        None => Vec::new(),
    };
    Ok((thread, turn, entries))
}

pub(super) async fn wait(
    owner: &ThreadRequestProcessor,
    source: ThreadId,
    conversation: &CodexThread,
    params: &DynamicToolCallParams,
    outgoing: &ThreadScopedOutgoingMessageSender,
    cancellation: &CancellationToken,
) -> Result<DynamicToolCallResult> {
    let Ok(args) = Wait::deserialize(&params.arguments) else {
        return forward(
            outgoing,
            params.clone(),
            Instant::now() + READ_TIMEOUT,
            cancellation,
        )
        .await
        .map(crate::dynamic_tools::decode_response)
        .map_err(Into::into);
    };
    let timeout = args.timeout_ms.unwrap_or(MAX_WAIT);
    ensure!(
        (1..=8).contains(&args.targets.len()) && timeout <= MAX_WAIT,
        "Wait needs 1–8 targets and at most 120,000 ms"
    );
    let deadline = Instant::now() + Duration::from_millis(timeout);
    // Desktop can observe for the entire requested timeout before returning a snapshot.
    let transport_deadline = deadline + READ_TIMEOUT;
    let snapshot_deadline = if timeout == 0 {
        deadline + Duration::from_secs(5)
    } else {
        deadline
    };
    let mut local = Vec::new();
    let mut remote = Vec::new();
    let mut ids = HashSet::new();
    let mut has_desktop = None;
    let caller = &DelegationSource::new(conversation);
    for target in args.targets {
        let local_target = async {
            let Ok(parsed) = WaitTarget::deserialize(&target) else {
                return Ok(None);
            };
            let Some(candidate) = ThreadToolTarget::lookup(
                owner,
                ThreadId::from_string(&parsed.thread_id).ok(),
                parsed.host_id.as_deref(),
            )
            .await
            else {
                return Ok(None);
            };
            if candidate.prefers_desktop(parsed.host_id.as_deref()) {
                if has_desktop.is_none() {
                    has_desktop = Some(outgoing.desktop_subscriber().await.is_some());
                }
                if has_desktop == Some(true) {
                    return Ok(None);
                }
            }
            let saved = match candidate
                .history(owner, caller, ThreadToolIntent::Observe)
                .await?
            {
                ToolHistory::Saved(_) => true,
                ToolHistory::Untouched => false,
                ToolHistory::Missing => return Ok(None),
                ToolHistory::Denied(reason) => bail!(reason),
            };
            Ok(Some((candidate.id, saved, parsed)))
        };
        match tokio::time::timeout_at(snapshot_deadline, local_target)
            .await
            .map_err(|_| anyhow::anyhow!("Timed out while locating wait targets"))??
        {
            Some((id, saved, parsed)) => {
                ensure!(
                    id != source && ids.insert(id),
                    "Cannot wait on the calling chat or duplicate chats"
                );
                local.push((id, saved, parsed));
            }
            None => remote.push(target),
        }
    }
    if local.is_empty() {
        return forward(outgoing, params.clone(), transport_deadline, cancellation)
            .await
            .map(crate::dynamic_tools::decode_response)
            .map_err(Into::into);
    }

    let remote_cancel = cancellation.child_token();
    let remote_wait = async {
        let mut request = params.clone();
        request.arguments["targets"] = json!(remote);
        forward(outgoing, request, transport_deadline, &remote_cancel)
            .await
            .and_then(remote_snapshot)
    };
    tokio::pin!(remote_wait);
    let remote_done = |result: &Result<Value, ForwardError>| match result {
        Ok(value) => !value["wake"].is_null(),
        Err(error) => matches!(error, ForwardError::NotSent),
    };
    let mut remote_result = None;
    let mut watchers: Vec<_> = if timeout > 0 {
        futures::future::join_all(
            local
                .iter()
                .map(|(id, _, _)| owner.thread_watch_manager.subscribe_loaded(*id)),
        )
        .await
        .into_iter()
        .flatten()
        .collect()
    } else {
        Vec::new()
    };
    let (mut polls, mut wake, mut errors) = loop {
        let snapshots =
            futures::future::join_all(local.iter().map(|(id, saved, target)| async move {
                let (thread, turn, entries) =
                    tokio::time::timeout_at(snapshot_deadline, snapshot(owner, *id, *saved))
                        .await
                        .map_err(|_| anyhow::anyhow!("Timed out while reading chat status"))??;
                let (mut poll, mut wake) = wait_snapshot(
                    &thread,
                    turn.as_ref(),
                    Some(&entries),
                    target.after_cursor.as_deref(),
                )
                .map_err(anyhow::Error::msg)?;
                poll["thread"]["hostId"] = json!(target.host_id);
                if let Some(wake) = wake.as_mut() {
                    wake["hostId"] = json!(target.host_id);
                }
                Ok::<_, anyhow::Error>((poll, wake))
            }));
        tokio::pin!(snapshots);
        let snapshots = tokio::select! {
            result = &mut snapshots => result,
            result = &mut remote_wait, if !remote.is_empty() && remote_result.is_none() => {
                remote_result = Some(result);
                snapshots.await
            }
        };
        let mut polls = Vec::new();
        let mut wake = None;
        let mut errors = Vec::new();
        for ((id, _, _), result) in local.iter().zip(snapshots) {
            match result {
                Ok((poll, next_wake)) => {
                    polls.push(poll);
                    wake = wake.or(next_wake);
                }
                Err(error) => errors.push(json!({"threadId":id,"message":error.to_string()})),
            }
        }
        if wake.is_some()
            || polls.is_empty()
            || Instant::now() >= deadline
            || remote_result.as_ref().is_some_and(remote_done)
        {
            break (polls, wake, errors);
        }
        tokio::select! {
            result = &mut remote_wait, if !remote.is_empty() && remote_result.is_none() => {
                let done = remote_done(&result);
                remote_result = Some(result);
                if done { break (polls, wake, errors); }
            }
            _ = async {
                futures::future::select_all(
                    watchers.iter_mut().map(|watcher| Box::pin(watcher.changed()))
                ).await
            }, if !watchers.is_empty() => {}
            () = tokio::time::sleep_until(deadline) => break (polls, wake, errors),
            () = tokio::time::sleep(Duration::from_secs(1)) => {}
        }
        watchers.retain(|watcher| watcher.has_changed().is_ok());
    };
    if !remote.is_empty() {
        let result = match remote_result {
            Some(result) => result,
            None => {
                if wake.is_some() {
                    remote_cancel.cancel();
                }
                remote_wait.await
            }
        };
        match result {
            Ok(mut value) => {
                if let Some(other_polls) = value["polls"].as_array_mut() {
                    polls.append(other_polls);
                }
                if !value["wake"].is_null() {
                    wake = wake.or_else(|| Some(value["wake"].take()));
                }
                if let Some(other_errors) = value["errors"].as_array_mut() {
                    errors.append(other_errors);
                }
            }
            Err(error) => {
                let reason = if remote_cancel.is_cancelled() {
                    "Not checked because a local target woke".to_owned()
                } else {
                    error.to_string()
                };
                errors.extend(remote.iter().map(|target| {
                    json!({"threadId":target["threadId"],"hostId":target["hostId"],"message":reason})
                }));
            }
        }
    }
    let mut result =
        json!({"timedOut":wake.is_none() && Instant::now() >= deadline,"wake":wake,"polls":polls});
    if !errors.is_empty() {
        result["errors"] = json!(errors);
    }
    Ok(text_result(&result))
}

fn remote_snapshot(mut raw: Value) -> Result<Value, ForwardError> {
    let text = raw["contentItems"]
        .as_array()
        .and_then(|items| items.first())
        .and_then(|item| item["text"].as_str());
    const INVALID: &str = "Desktop did not return a wait snapshot";
    if raw["success"].as_bool() != Some(true) {
        let message = raw["errorMessage"].as_str().or(text).unwrap_or(INVALID);
        return Err(ForwardError::Failed(message.to_owned()));
    }
    text.and_then(|text| serde_json::from_str::<Value>(text).ok())
        .or_else(|| raw.get_mut("structuredContent").map(Value::take))
        .filter(Value::is_object)
        .ok_or_else(|| ForwardError::Failed(INVALID.to_owned()))
}
