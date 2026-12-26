//! Delivers an approved Desktop MCP message to an unambiguous local saved thread.

use super::thread_input::ensure_direct_input_allowed;
use super::thread_processor::ThreadRequestProcessor;
use super::thread_processor::ThreadResumeTarget;
use super::thread_processor::thread_resume_account;
use crate::config_manager::ModelSelection;
use anyhow::Context;
use anyhow::Result;
use codex_app_server_protocol::ThreadResumeParams;
use codex_core::CodexThread;
use codex_mcp::McpDispatchPhase;
use codex_mcp::McpToolDispatchAdmission;
use codex_protocol::ThreadId;
use codex_protocol::items::FunctionCallOutputKind;
use codex_protocol::mcp::CallToolResult;
use codex_protocol::models::FunctionCallOutputBody;
use codex_protocol::models::FunctionCallOutputPayload;
use codex_protocol::models::ResponseItem;
use codex_protocol::openai_models::ReasoningEffort;
use codex_protocol::protocol::ThreadSettingsOverrides;
use codex_protocol::turn_input::AnnotatedResponseItem;
use codex_protocol::turn_input::ResponseItemAnnotations;
use codex_protocol::turn_input::TurnInput;
use codex_protocol::turn_input::TurnInputRequest;
use codex_protocol::turn_input::TurnInputSubmission;
use codex_protocol::turn_input::delegated_prompt;
use codex_thread_store::LocalHistoryAccount;
use codex_thread_store::LocalThreadStore;
use codex_thread_store::ReadThreadParams;
use codex_thread_store::StoredThread;
use serde::Deserialize;
use serde_json::Value;
use serde_json::json;
use std::sync::Arc;
use tokio::sync::OnceCell;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SendArguments {
    host_id: Option<String>,
    thread_id: String,
    prompt: String,
    model: Option<String>,
    thinking: Option<ReasoningEffort>,
}

pub(crate) fn install(
    processor: &Arc<ThreadRequestProcessor>,
) -> Arc<codex_mcp::McpToolDispatchHook> {
    let owner = Arc::clone(processor);
    let hook: Arc<codex_mcp::McpToolDispatchHook> =
        Arc::new(move |source, tool, args, phase, admission| {
            let owner = Arc::clone(&owner);
            Box::pin(async move {
                match tool {
                    "send_message_to_thread" => {
                        deliver(&owner, source, args, phase, admission).await
                    }
                    #[cfg(unix)]
                    "create_thread" => {
                        super::desktop_thread_lifecycle::create(
                            &owner, source, args, phase, admission,
                        )
                        .await
                    }
                    #[cfg(unix)]
                    "fork_thread" => {
                        super::desktop_thread_lifecycle::fork(
                            &owner, source, args, phase, admission,
                        )
                        .await
                    }
                    #[cfg(unix)]
                    "set_thread_title" | "set_thread_archived" => {
                        super::desktop_thread_updates::dispatch(
                            &owner, source, tool, args, phase, admission,
                        )
                        .await
                    }
                    _ => Ok(None),
                }
            })
        });
    let _ = processor
        .thread_state_manager
        .mcp_tool_dispatch
        .set(Arc::downgrade(&hook));
    hook
}

#[tracing::instrument(skip_all)]
async fn deliver(
    processor: &ThreadRequestProcessor,
    source_id: ThreadId,
    arguments: &Value,
    phase: McpDispatchPhase,
    admission: McpToolDispatchAdmission<'_>,
) -> Result<Option<CallToolResult>> {
    let args: SendArguments = match Deserialize::deserialize(arguments) {
        Ok(args) => args,
        Err(error) => return desktop_required(phase, error),
    };
    let Ok(target_id) = ThreadId::from_string(&args.thread_id) else {
        return Ok(None);
    };
    // "local" means the Desktop machine, not this SSH server. Other aliases
    // are opaque here: a loaded UUID is authoritative, but a cold copy can have
    // been moved. Give Desktop first refusal for explicitly routed cold chats.
    if args.host_id.as_deref() == Some("local") {
        return Ok(None);
    }
    let loaded_target = processor.thread_manager.get_thread(target_id).await.ok();
    let is_loaded = loaded_target.is_some();
    if !is_loaded && args.host_id.is_some() && phase == McpDispatchPhase::BeforeRemote {
        return Ok(None);
    }

    let ineligible = |reason: &str| match phase {
        McpDispatchPhase::BeforeRemote => Ok(None),
        McpDispatchPhase::RemoteNotSent => anyhow::bail!(
            "Desktop connection was lost or replaced; local delegation is not available: {reason}"
        ),
    };
    if target_id == source_id {
        return ineligible("cannot delegate to the calling thread");
    }
    let source = processor.thread_manager.get_thread(source_id).await?;
    if source.configured_snapshot().await.ephemeral
        || source.session_isolation() != codex_extension_api::SessionIsolation::Inherit
    {
        return ineligible("the calling thread is ephemeral or isolated");
    }
    let target = match read_local_thread(
        processor,
        &DelegationSource::new(&source),
        target_id,
        loaded_target.as_deref(),
        ThreadToolIntent::Prepare,
    )
    .await?
    {
        ToolHistory::Saved(target) => target,
        ToolHistory::Denied(reason) => return ineligible(&reason),
        ToolHistory::Untouched | ToolHistory::Missing => return Ok(None),
    };
    drop(loaded_target);
    if target.rollout_path.is_none() || target.archived_at.is_some() {
        return ineligible("the target must be an unarchived saved local thread");
    }
    if matches!(
        target.source,
        codex_protocol::protocol::SessionSource::SubAgent(
            codex_protocol::protocol::SubAgentSource::ThreadSpawn { .. }
        )
    ) && !is_loaded
    {
        return ineligible("a cold subagent must be resumed through its parent");
    }
    let prompt = delegated_prompt(&source_id.to_string(), &args.prompt);
    if args
        .model
        .as_deref()
        .is_some_and(|model| model.trim().is_empty())
    {
        return ineligible("the model must not be empty");
    }

    if !is_loaded {
        let owner = processor.clone();
        let thread_id = args.thread_id.clone();
        // Once Core registers the thread, app-server must finish attaching its
        // listener even if the calling turn cancels or times out. This task only
        // loads the target; submission still needs current admission below.
        processor
            .background_tasks
            .spawn(async move {
                owner
                    .thread_resume(
                        ThreadResumeTarget::DaemonRecovery(None),
                        ThreadResumeParams {
                            thread_id,
                            exclude_turns: true,
                            ..Default::default()
                        },
                        /*app_server_client_name*/ None,
                        /*app_server_client_version*/ None,
                        Default::default(),
                    )
                    .await
            })
            .await
            .context("Local delegation could not resume the target thread")?
            .map_err(|error| anyhow::anyhow!(error.message))?;
    }
    // Archive and delete both take the exclusive list permit. Recheck after a
    // cold load, which needs its own permit and can race either operation.
    let mut permit = processor
        .thread_list_state_permit
        .acquire_resume(/*shared*/ true)
        .await
        .map_err(|error| anyhow::anyhow!(error.message))?;
    permit.finish_probe();
    if processor
        .pending_thread_unloads
        .lock()
        .await
        .contains_key(&target_id)
    {
        return ineligible("the target thread is closing");
    }
    let thread = processor
        .thread_manager
        .get_thread(target_id)
        .await
        .context("The target is unavailable or must be resumed through its parent")?;
    if thread.configured_snapshot().await.ephemeral
        || thread.session_isolation() != codex_extension_api::SessionIsolation::Inherit
    {
        return ineligible("the target is ephemeral or isolated");
    }
    if thread
        .read_thread(
            /*include_archived*/ true, /*include_history*/ false,
        )
        .await?
        .archived_at
        .is_some()
    {
        return ineligible("the target is archived");
    }
    if let Err(error) = ensure_direct_input_allowed(&thread).await {
        return ineligible(&error.message);
    }
    processor
        .config_manager
        .check_thread_model_provider_for_selection(
            &thread,
            ModelSelection::CurrentWindow(args.model.as_deref()),
        )
        .await?;
    let input = delegation_input("send_message_to_thread", prompt);
    admission.begin_delivery()?;
    let outcome = thread
        .start_or_steer_turn(TurnInputRequest::new(input).with_thread_settings(
            ThreadSettingsOverrides {
                model: args.model,
                effort: args.thinking.map(Some),
                ..Default::default()
            },
        ))
        .await?;
    match outcome {
        TurnInputSubmission::Started { turn_id, .. }
        | TurnInputSubmission::Steered { turn_id, .. } => Ok(mcp_result(
            json!({"threadId": args.thread_id, "turnId": turn_id}),
            /*is_error*/ false,
        )),
        TurnInputSubmission::NotSubmitted {
            reason: codex_core::NotSubmittedReason::ServerDraining,
        } => anyhow::bail!("The server is draining and did not accept the delegation"),
        TurnInputSubmission::NotSubmitted { reason } => ineligible(&format!(
            "the target did not accept the delegation: {reason:?}"
        )),
        TurnInputSubmission::Accepted => {
            anyhow::bail!("The target accepted delegation without a start or steer confirmation")
        }
    }
}

/// Select an authorized local target before a tool observes or checkpoints it.
#[tracing::instrument(skip_all)]
pub(super) async fn read_local_thread(
    processor: &ThreadRequestProcessor,
    source: &DelegationSource<'_>,
    thread_id: ThreadId,
    loaded: Option<&CodexThread>,
    intent: ThreadToolIntent,
) -> Result<ToolHistory> {
    // The creation record is immutable. If the writer has already published it,
    // the same identity is available from the saved rollout instead.
    let pending = match (
        loaded,
        processor
            .thread_store
            .as_any()
            .downcast_ref::<LocalThreadStore>(),
    ) {
        (Some(thread), Some(store)) => store
            .read_unpersisted_thread(thread_id)
            .await
            .map(|meta| (thread, meta)),
        _ => None,
    };
    let (writer, target) = match pending {
        Some((thread, meta)) => (Some(thread), meta),
        None => match read_saved_thread(processor, thread_id).await? {
            Some(target) => (None, target),
            None => return Ok(ToolHistory::Missing),
        },
    };
    if let Some(reason) = delegation_owner_mismatch(processor, source, &target).await? {
        return Ok(ToolHistory::Denied(reason));
    }
    let Some(thread) = writer else {
        return Ok(ToolHistory::Saved(Box::new(target)));
    };
    if !matches!(intent, ThreadToolIntent::Prepare) {
        return Ok(ToolHistory::Untouched);
    }
    if thread.session_isolation() != codex_extension_api::SessionIsolation::Inherit
        || thread.configured_snapshot().await.ephemeral
        || ensure_direct_input_allowed(thread).await.is_err()
    {
        return Ok(ToolHistory::Missing);
    }
    thread.checkpoint_preparation().await?;
    let target = thread
        .read_thread(
            /*include_archived*/ true, /*include_history*/ false,
        )
        .await?;
    Ok(ToolHistory::Saved(Box::new(target)))
}

pub(super) async fn read_saved_thread(
    processor: &ThreadRequestProcessor,
    thread_id: ThreadId,
) -> Result<Option<StoredThread>> {
    match processor
        .thread_store
        .read_thread(ReadThreadParams {
            thread_id,
            include_archived: true,
            include_history: false,
        })
        .await
    {
        Ok(thread) => Ok(Some(thread)),
        Err(error) if error.is_missing_for_read(thread_id) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// A UUID selected by a thread tool. A loaded chat makes a host alias authoritative.
#[cfg(unix)]
pub(super) struct ThreadToolTarget {
    pub id: ThreadId,
    loaded: Option<Arc<CodexThread>>,
}

#[derive(Clone, Copy)]
pub(super) enum ThreadToolIntent {
    Observe,
    Edit,
    Prepare,
}

pub(super) enum ToolHistory {
    Saved(Box<StoredThread>),
    Untouched,
    Missing,
    Denied(String),
}

#[cfg(unix)]
impl ThreadToolTarget {
    pub(super) async fn lookup(
        owner: &ThreadRequestProcessor,
        id: Option<ThreadId>,
        host_id: Option<&str>,
    ) -> Option<Self> {
        // "local" means the Desktop machine, not this server.
        let id = id.filter(|_| host_id != Some("local"))?;
        let loaded = owner.thread_manager.get_thread(id).await.ok();
        Some(Self { id, loaded })
    }

    pub(super) fn prefers_desktop(&self, host_id: Option<&str>) -> bool {
        self.loaded.is_none() && host_id.is_some()
    }

    #[tracing::instrument(skip_all)]
    pub(super) async fn history(
        &self,
        owner: &ThreadRequestProcessor,
        source: &DelegationSource<'_>,
        intent: ThreadToolIntent,
    ) -> Result<ToolHistory> {
        use codex_protocol::protocol::SessionSource;
        use codex_protocol::protocol::SubAgentSource;

        let editing = matches!(intent, ThreadToolIntent::Edit);
        let is_worker = |source: &SessionSource| {
            matches!(
                source,
                SessionSource::SubAgent(SubAgentSource::ThreadSpawn { .. })
            )
        };
        if let Some(loaded) = &self.loaded {
            let config = loaded.configured_snapshot().await;
            if config.ephemeral
                || loaded.session_isolation() != codex_extension_api::SessionIsolation::Inherit
            {
                return Ok(ToolHistory::Denied(
                    "This chat is ephemeral or isolated".to_owned(),
                ));
            }
            if editing && is_worker(&config.session_source) {
                return Ok(ToolHistory::Denied("This chat is a subagent".to_owned()));
            }
        }
        let history =
            read_local_thread(owner, source, self.id, self.loaded.as_deref(), intent).await?;
        if editing && matches!(&history, ToolHistory::Saved(stored) if is_worker(&stored.source)) {
            return Ok(ToolHistory::Denied("This chat is a subagent".to_owned()));
        }
        Ok(history)
    }
}

/// The caller's saved account identity, read only when a tool needs it.
pub(super) struct DelegationSource<'a> {
    thread: &'a CodexThread,
    account: OnceCell<LocalHistoryAccount>,
}

impl<'a> DelegationSource<'a> {
    pub(super) fn new(thread: &'a CodexThread) -> Self {
        Self {
            thread,
            account: OnceCell::new(),
        }
    }

    pub(super) async fn account(&self) -> Result<&LocalHistoryAccount> {
        Ok(self
            .account
            .get_or_try_init(|| async {
                self.thread
                    .read_thread(
                        /*include_archived*/ false, /*include_history*/ false,
                    )
                    .await
                    .map(|stored| LocalHistoryAccount {
                        account_id: stored.creator_account_id,
                        user_id: stored.creator_user_id,
                    })
            })
            .await?)
    }
}

#[tracing::instrument(skip_all)]
async fn delegation_owner_mismatch(
    processor: &ThreadRequestProcessor,
    source: &DelegationSource<'_>,
    target: &StoredThread,
) -> Result<Option<String>> {
    if let Err(error) = thread_resume_account::check_owner(
        &processor.config.features,
        &processor.auth_manager,
        target,
    ) {
        return Ok(Some(error.message));
    }
    if target.creator_account_id.is_some() || target.creator_user_id.is_some() {
        let account = source.account().await?;
        if target.creator_account_id != account.account_id
            || target.creator_user_id != account.user_id
        {
            return Ok(Some(
                "`threadId` belongs to another account or workspace".to_owned(),
            ));
        }
    }
    Ok(None)
}

pub(super) fn delegation_input(tool_name: &str, prompt: String) -> TurnInput {
    TurnInput::AnnotatedResponseItem(AnnotatedResponseItem {
        item: ResponseItem::FunctionCallOutput {
            id: None,
            call_id: None,
            name: Some(tool_name.to_owned()),
            namespace: Some("codex_app".to_owned()),
            output: FunctionCallOutputPayload {
                body: FunctionCallOutputBody::Text(prompt),
                success: None,
            },
            internal_chat_message_metadata_passthrough: None,
        },
        annotations: ResponseItemAnnotations {
            retain: true,
            kind: Some(FunctionCallOutputKind::Delegation),
        },
    })
}

pub(super) fn mcp_result(value: Value, is_error: bool) -> Option<CallToolResult> {
    Some(CallToolResult {
        content: vec![json!({"type": "text", "text": value.to_string()})],
        structured_content: None,
        is_error: Some(is_error),
        meta: None,
    })
}

pub(super) fn desktop_required(
    phase: McpDispatchPhase,
    reason: impl std::fmt::Display,
) -> Result<Option<CallToolResult>> {
    match phase {
        McpDispatchPhase::BeforeRemote => Ok(None),
        McpDispatchPhase::RemoteNotSent => anyhow::bail!(
            "Desktop connection was lost or replaced; this call requires Desktop: {reason}"
        ),
    }
}
