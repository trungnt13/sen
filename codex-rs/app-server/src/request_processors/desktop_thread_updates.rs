//! Host-owned rename and archive operations shared by Desktop tool transports.

use super::desktop_thread_message::DelegationSource;
use super::desktop_thread_message::ThreadToolIntent;
use super::desktop_thread_message::ThreadToolTarget;
use super::desktop_thread_message::ToolHistory;
use super::desktop_thread_message::desktop_required;
use super::desktop_thread_message::mcp_result;
use super::thread_processor::ThreadRequestProcessor;
use anyhow::Context;
use anyhow::Result;
use anyhow::ensure;
use codex_app_server_protocol::ThreadArchiveParams;
use codex_app_server_protocol::ThreadSetNameParams;
use codex_app_server_protocol::ThreadUnarchiveParams;
use codex_core::CodexThread;
use codex_mcp::McpDispatchPhase;
use codex_mcp::McpToolDispatchAdmission;
use codex_protocol::ThreadId;
use codex_protocol::mcp::CallToolResult;
use serde::Deserialize;
use serde_json::Value;
use serde_json::json;

pub(crate) fn handles(tool: &str) -> bool {
    matches!(tool, "set_thread_title" | "set_thread_archived")
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Rename {
    thread_id: Option<String>,
    host_id: Option<String>,
    source: Option<String>,
    title: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Archive {
    thread_id: Option<String>,
    host_id: Option<String>,
    source: Option<String>,
    archived: bool,
}

pub(super) enum Update {
    Rename(String),
    Archive(bool),
}

pub(super) async fn dispatch(
    owner: &ThreadRequestProcessor,
    source: ThreadId,
    tool: &str,
    args: &Value,
    phase: McpDispatchPhase,
    admission: McpToolDispatchAdmission<'_>,
) -> Result<Option<CallToolResult>> {
    let conversation = owner.thread_manager.get_thread(source).await?;
    match prepare(owner, source, &conversation, tool, args, phase).await? {
        Prepared::Local(target, update) => {
            admission.begin_delivery()?;
            let value = finish(owner, target, update).await?;
            Ok(mcp_result(value, /*is_error*/ false))
        }
        Prepared::Remote(reason) => desktop_required(phase, reason),
        Prepared::DesktopFirst => Ok(None),
    }
}

pub(super) enum Prepared {
    Local(ThreadToolTarget, Update),
    Remote(String),
    DesktopFirst,
}

pub(super) async fn prepare(
    owner: &ThreadRequestProcessor,
    source_id: ThreadId,
    source: &CodexThread,
    tool: &str,
    args: &Value,
    phase: McpDispatchPhase,
) -> Result<Prepared> {
    let parse = if tool == "set_thread_title" {
        Rename::deserialize(args)
            .map(|a| (a.thread_id, a.host_id, a.source, Update::Rename(a.title)))
    } else {
        Archive::deserialize(args).map(|a| {
            (
                a.thread_id,
                a.host_id,
                a.source,
                Update::Archive(a.archived),
            )
        })
    };
    let (id, host, source_kind, update) = match parse {
        Ok(args) => args,
        Err(error) => return Ok(Prepared::Remote(error.to_string())),
    };
    let remote = |reason: &str| Ok(Prepared::Remote(reason.to_owned()));
    if source_kind.as_deref().is_some_and(|kind| kind != "codex") {
        return remote("the selected destination is not on this host");
    }
    let id = match id.as_deref() {
        Some(id) => ThreadId::from_string(id).ok(),
        None => Some(source_id),
    };
    let Some(target) = ThreadToolTarget::lookup(owner, id, host.as_deref()).await else {
        return remote("the selected destination is not on this host");
    };
    if phase == McpDispatchPhase::BeforeRemote && target.prefers_desktop(host.as_deref()) {
        return Ok(Prepared::DesktopFirst);
    }
    if source.configured_snapshot().await.ephemeral
        || source.session_isolation() != codex_extension_api::SessionIsolation::Inherit
    {
        return remote("the calling chat is ephemeral or isolated");
    }
    match target
        .history(
            owner,
            &DelegationSource::new(source),
            ThreadToolIntent::Edit,
        )
        .await?
    {
        ToolHistory::Saved(_) | ToolHistory::Untouched => {}
        ToolHistory::Missing => return remote("threadId is not stored here"),
        ToolHistory::Denied(reason) => return Ok(Prepared::Remote(reason)),
    }
    ensure!(
        !(target.id == source_id && matches!(update, Update::Archive(true))),
        "Cannot archive the calling chat"
    );
    Ok(Prepared::Local(target, update))
}

pub(super) async fn finish(
    owner: &ThreadRequestProcessor,
    target: ThreadToolTarget,
    update: Update,
) -> Result<Value> {
    // Finish admitted changes even if the calling tool is cancelled.
    let owner = owner.clone();
    owner
        .background_tasks
        .clone()
        .spawn(async move { execute(&owner, &target, update).await })
        .await
        .context("The local thread update task stopped")?
}

async fn execute(
    owner: &ThreadRequestProcessor,
    target: &ThreadToolTarget,
    update: Update,
) -> Result<Value> {
    let thread_id = target.id.to_string();
    match update {
        Update::Rename(name) => {
            let title = owner
                .thread_set_name(
                    /*request_id*/ None,
                    ThreadSetNameParams {
                        thread_id: thread_id.clone(),
                        name,
                    },
                )
                .await
                .map_err(|error| anyhow::anyhow!(error.message))?;
            Ok(json!({"threadId": thread_id, "title": title}))
        }
        Update::Archive(archived) => {
            if archived {
                owner
                    .thread_archive(
                        /*request_id*/ None,
                        ThreadArchiveParams {
                            thread_id: thread_id.clone(),
                        },
                    )
                    .await
            } else {
                owner
                    .thread_unarchive(
                        /*request_id*/ None,
                        ThreadUnarchiveParams {
                            thread_id: thread_id.clone(),
                        },
                    )
                    .await
            }
            .map_err(|error| anyhow::anyhow!(error.message))?;
            Ok(json!({"threadId": thread_id, "archived": archived}))
        }
    }
}
