//! Locally authorized create and fork calls on the Desktop MCP surface.

use super::desktop_thread_message::delegation_input;
use super::desktop_thread_message::desktop_required;
use super::desktop_thread_message::mcp_result;
use super::thread_input::ensure_direct_input_allowed;
use super::thread_processor::LocalThreadCreation;
use super::thread_processor::ThreadCreationRequest;
use super::thread_processor::ThreadRequestProcessor;
use super::thread_processor::thread_resume_account;
use crate::config_manager::ModelSelection;
use anyhow::Context;
use anyhow::Result;
use codex_app_server_protocol::ThreadForkParams;
use codex_core::CodexThread;
use codex_core::StartIfIdleSubmission;
use codex_core::config::ConfigOverrides;
use codex_features::Feature;
use codex_mcp::McpDispatchPhase;
use codex_mcp::McpToolDispatchAdmission;
use codex_protocol::ThreadId;
use codex_protocol::config_types::SERVICE_TIER_DEFAULT_REQUEST_VALUE;
use codex_protocol::config_types::SandboxMode;
use codex_protocol::config_types::ServiceTier;
use codex_protocol::dynamic_tools::DynamicToolSpec;
use codex_protocol::mcp::CallToolResult;
use codex_protocol::openai_models::ReasoningEffort;
use codex_protocol::protocol::SandboxPolicy;
use codex_protocol::protocol::ThreadSettingsOverrides;
use codex_protocol::turn_input::TurnInputRequest;
use codex_protocol::turn_input::delegated_prompt;
use codex_protocol::user_input::MAX_USER_INPUT_TEXT_CHARS;
use codex_thread_store::ReadThreadParams;
use serde::Deserialize;
use serde_json::Value;
use serde_json::json;
use std::path::Path;
use std::path::PathBuf;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CreateArguments {
    target: Destination,
    prompt: String,
    title: Option<String>,
    model: Option<String>,
    thinking: Option<ReasoningEffort>,
    speed: Option<String>,
}

#[derive(Deserialize)]
#[serde(
    tag = "type",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
enum Destination {
    Project {
        project_id: String,
        environment: Environment,
    },
    Projectless {
        directory_name: Option<String>,
    },
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case", deny_unknown_fields)]
enum Environment {
    Local,
    Worktree {
        #[serde(rename = "startingState")]
        _starting_state: Option<Value>,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ForkArguments {
    thread_id: Option<String>,
    environment: Option<ForkEnvironment>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case", deny_unknown_fields)]
enum ForkEnvironment {
    SameDirectory,
    Worktree,
}

#[tracing::instrument(skip_all)]
pub(super) async fn create(
    processor: &ThreadRequestProcessor,
    source_id: ThreadId,
    arguments: Value,
    phase: McpDispatchPhase,
    admission: McpToolDispatchAdmission<'_>,
) -> Result<Option<CallToolResult>> {
    let args: CreateArguments = match serde_json::from_value(arguments) {
        Ok(args) => args,
        Err(error) => return desktop_required(phase, error),
    };
    let source = processor.thread_manager.get_thread(source_id).await?;
    let snapshot = source.config_snapshot().await;
    if snapshot.ephemeral
        || source.session_isolation() != codex_extension_api::SessionIsolation::Inherit
        || snapshot.environment_selections().iter().any(|environment| {
            environment.environment_id != codex_exec_server::LOCAL_ENVIRONMENT_ID
        })
    {
        return desktop_required(
            phase,
            "the calling thread is ephemeral, isolated, or remote",
        );
    }

    let mut project_id = None;
    let (cwd, offline_projectless) = match args.target {
        Destination::Project {
            project_id: id,
            environment: Environment::Local,
        } => {
            if let Some(cwd) = local_directory(Path::new(&id)).await {
                (cwd, false)
            } else {
                let Some(project) = processor.thread_store.read_project(id.clone()).await? else {
                    return desktop_required(
                        phase,
                        "`target.projectId` needs Desktop; an absolute directory on this host works without Desktop",
                    );
                };
                let [root] = project.roots.as_slice() else {
                    return desktop_required(
                        phase,
                        "`target.projectId` has no unambiguous local root; pass an absolute directory on this host",
                    );
                };
                let Some(cwd) = local_directory(Path::new(&root.path)).await else {
                    return desktop_required(
                        phase,
                        "`target.projectId` has no accessible local root; pass an absolute directory on this host",
                    );
                };
                project_id = Some(id);
                (cwd, false)
            }
        }
        Destination::Project {
            environment: Environment::Worktree { .. },
            ..
        } => {
            return desktop_required(
                phase,
                "`target.environment: worktree` needs Desktop to prepare the requested checkout",
            );
        }
        Destination::Projectless { directory_name } => {
            if phase == McpDispatchPhase::BeforeRemote || directory_name.is_some() {
                return desktop_required(phase, "`target.directoryName` needs Desktop");
            }
            (snapshot.cwd().to_path_buf(), true)
        }
    };
    let prompt = delegated_prompt(&source_id.to_string(), &args.prompt);
    if args.prompt.trim().is_empty() || prompt.chars().count() > MAX_USER_INPUT_TEXT_CHARS {
        return desktop_required(phase, "`prompt` is empty or exceeds the turn input limit");
    }
    let same_cwd = snapshot.cwd().as_path() == cwd;
    if !same_cwd
        && matches!(
            snapshot.sandbox_policy(),
            SandboxPolicy::ExternalSandbox { .. }
        )
    {
        anyhow::bail!("Cannot change cwd under an external sandbox");
    }
    // Do not export the source's grants to another project or implicitly trust
    // a directory selected by the agent. Unknown destinations get read-only.
    let destination_config = if same_cwd {
        source.config().await
    } else {
        std::sync::Arc::new(
            processor
                .config_manager
                .load_with_overrides(
                    /*config_overrides*/ None,
                    ConfigOverrides {
                        cwd: Some(cwd.clone()),
                        ..Default::default()
                    },
                )
                .await?,
        )
    };
    let sandbox_mode = if !same_cwd
        && (!snapshot.full_access
            || (destination_config.active_project.trust_level.is_none()
                && !destination_config.config_layer_stack.is_projectless()))
    {
        if destination_config
            .permissions
            .active_permission_profile()
            .is_some_and(|profile| !profile.id.starts_with(':'))
        {
            anyhow::bail!(
                "Cannot replace a named destination permission profile with read-only mode"
            );
        }
        Some(SandboxMode::ReadOnly)
    } else {
        None
    };
    let model = args.model.unwrap_or(snapshot.model);
    let service_tier = match args.speed.as_deref() {
        None => snapshot.service_tier.clone().map(Some),
        Some("standard") => Some(Some(SERVICE_TIER_DEFAULT_REQUEST_VALUE.to_owned())),
        Some(speed) => {
            let tier = match speed {
                "fast" if destination_config.features.enabled(Feature::FastMode) => {
                    Some(ServiceTier::Fast.request_value())
                }
                "ultrafast" if destination_config.features.enabled(Feature::UltrafastMode) => {
                    Some("ultrafast")
                }
                _ => None,
            };
            let Some(tier) = tier else {
                return desktop_required(phase, format!("`speed: {speed}` needs Desktop"));
            };
            let info = source
                .model_info(&model, &destination_config.to_models_manager_config())
                .await;
            if codex_protocol::openai_models::is_native_runtime_model(&model)
                || !info.supports_service_tier(tier)
            {
                return desktop_required(
                    phase,
                    format!("`speed: {speed}` needs Desktop for this model"),
                );
            }
            Some(Some(tier.to_owned()))
        }
    };
    let name = args
        .title
        .as_deref()
        .and_then(codex_core::util::normalize_thread_name);
    let overrides = ConfigOverrides {
        cwd: Some(cwd),
        model: Some(model),
        model_provider: Some(snapshot.model_provider_id),
        service_tier,
        approval_policy: same_cwd.then_some(snapshot.approval_policy),
        approvals_reviewer: same_cwd.then_some(snapshot.approvals_reviewer),
        permission_profile: same_cwd.then_some(snapshot.permission_profile),
        sandbox_mode,
        ..Default::default()
    };

    let owner = processor.clone();
    let request = local_creation_request(processor, source_id, &source, &admission).await?;
    let thread_id = processor
        .background_tasks
        .spawn(async move {
            ThreadRequestProcessor::thread_start_task(
                owner.listener_task_context(),
                owner.thread_store.clone(),
                owner.config_manager.clone(),
                request,
                Some("Codex Desktop".to_owned()),
                /*app_server_client_version*/ None,
                Default::default(),
                /*config_overrides*/ None,
                overrides,
                /*disable_implicit_project_trust*/ true,
                /*dynamic_tools*/ None,
                /*explicit_instructions*/ None,
                Vec::new(),
                /*history_mode*/ None,
                /*session_start_source*/ None,
                /*thread_source*/ None,
                project_id,
                name,
                /*daybreak_enabled*/ None,
                /*daybreak_program_propagation_enrolled*/ None,
                /*environment_requests*/ None,
                /*service_name*/ None,
                /*allow_provider_model_fallback*/ false,
                /*experimental_raw_events*/ false,
                /*request_trace*/ None,
                owner.initial_config_warnings.clone(),
            )
            .await
        })
        .await
        .context("The local thread startup task stopped")?
        .map_err(|error| anyhow::anyhow!(error.message))?;

    let thread = processor.thread_manager.get_thread(thread_id).await?;
    // A failure before the first turn must still leave a discoverable ID.
    thread.checkpoint_preparation().await?;
    processor
        .config_manager
        .check_thread_model_provider_for_selection(&thread, ModelSelection::CurrentWindow(None))
        .await?;
    let input = delegation_input("create_thread", prompt);
    admission.begin_delivery()?;
    let outcome = thread
        .start_turn_if_idle(TurnInputRequest::new(input).with_thread_settings(
            ThreadSettingsOverrides {
                effort: args.thinking.map(Some),
                ..Default::default()
            },
        ))
        .await?;
    if !matches!(outcome, StartIfIdleSubmission::Started { .. }) {
        anyhow::bail!("the new thread did not accept its first turn");
    }
    let cwd_note = if offline_projectless {
        " Desktop was unavailable, so the chat was created in the calling chat's working directory."
    } else {
        ""
    };
    Ok(mcp_result(
        json!({
            "threadId": thread_id,
            "instructions": format!(
                "Follow progress with wait_threads using threadId.{cwd_note} Include the following on its own line in your final reply.\n::created-thread{{threadId=\"{thread_id}\"}}"
            ),
        }),
        /*is_error*/ false,
    ))
}

#[tracing::instrument(skip_all)]
pub(super) async fn fork(
    processor: &ThreadRequestProcessor,
    source_id: ThreadId,
    arguments: Value,
    phase: McpDispatchPhase,
    admission: McpToolDispatchAdmission<'_>,
) -> Result<Option<CallToolResult>> {
    let args: ForkArguments = match serde_json::from_value(arguments) {
        Ok(args) => args,
        Err(error) => return desktop_required(phase, error),
    };
    if matches!(args.environment, Some(ForkEnvironment::Worktree)) {
        return desktop_required(
            phase,
            "`environment: worktree` needs Desktop to prepare the requested checkout",
        );
    }
    let target_id = match args.thread_id {
        None => source_id,
        Some(id) => match ThreadId::from_string(&id) {
            Ok(id) => id,
            Err(error) => {
                return desktop_required(phase, format!("`threadId` is not a local ID: {error}"));
            }
        },
    };
    let source = processor.thread_manager.get_thread(source_id).await?;
    if source.configured_snapshot().await.ephemeral
        || source.session_isolation() != codex_extension_api::SessionIsolation::Inherit
    {
        return desktop_required(phase, "the calling thread is ephemeral or isolated");
    }
    let loaded_target = processor.thread_manager.get_thread(target_id).await.ok();
    if let Some(target) = &loaded_target
        && (target.session_isolation() != codex_extension_api::SessionIsolation::Inherit
            || ensure_direct_input_allowed(target).await.is_err()
            || target.configured_snapshot().await.ephemeral)
    {
        return desktop_required(
            phase,
            "`threadId` does not identify an independently forkable local thread",
        );
    }
    let target = match processor
        .thread_store
        .read_thread(ReadThreadParams {
            thread_id: target_id,
            include_archived: true,
            include_history: false,
        })
        .await
    {
        Ok(target) => target,
        Err(error) if error.is_missing_for_read(target_id) => {
            let Some(target) = loaded_target else {
                return desktop_required(
                    phase,
                    "`threadId` does not identify a saved local thread",
                );
            };
            target.checkpoint_preparation().await?;
            target
                .read_thread(
                    /*include_archived*/ true, /*include_history*/ false,
                )
                .await?
        }
        Err(error) => return Err(error.into()),
    };
    if target.archived_at.is_some() || target.rollout_path.is_none() {
        return desktop_required(phase, "`threadId` is archived or unsaved");
    }
    if let Err(error) = thread_resume_account::check_owner(
        &processor.config.features,
        &processor.auth_manager,
        &target,
    ) {
        return desktop_required(phase, error.message);
    }
    if target.creator_account_id.is_some() || target.creator_user_id.is_some() {
        let source = source
            .read_thread(
                /*include_archived*/ false, /*include_history*/ false,
            )
            .await?;
        if target.creator_account_id != source.creator_account_id
            || target.creator_user_id != source.creator_user_id
        {
            return desktop_required(phase, "`threadId` belongs to another account or workspace");
        }
    }
    let owner = processor.clone();
    let request = local_creation_request(processor, source_id, &source, &admission).await?;
    let thread_id = processor
        .background_tasks
        .spawn(async move {
            owner
                .thread_fork_inner(
                    request,
                    ThreadForkParams {
                        thread_id: target_id.to_string(),
                        exclude_turns: true,
                        ..Default::default()
                    },
                    Some("Codex Desktop".to_owned()),
                    /*app_server_client_version*/ None,
                    Default::default(),
                )
                .await
        })
        .await
        .context("The local thread fork task stopped")?
        .map_err(|error| anyhow::anyhow!(error.message))?;
    Ok(mcp_result(
        json!({
            "threadId": thread_id,
            "sourceThreadId": target_id,
            "environment": {"type": "same-directory"},
            "continuation": "The fork contains completed history only. If the source thread was running, the active turn and unfinished response are not in the child. Send a follow-up message to threadId only if the task requires work to continue there."
        }),
        /*is_error*/ false,
    ))
}

async fn local_creation_request(
    processor: &ThreadRequestProcessor,
    source_id: ThreadId,
    source: &CodexThread,
    admission: &McpToolDispatchAdmission<'_>,
) -> Result<ThreadCreationRequest> {
    let dynamic_tools = source
        .dynamic_tools()
        .await
        .iter()
        .filter(|tool| matches!(tool, DynamicToolSpec::Namespace(namespace) if namespace.name == "codex_app"))
        .cloned()
        .collect();
    admission.begin_delivery()?;
    let child_id = processor.thread_manager.reserve_thread_id();
    Ok(ThreadCreationRequest::Local(LocalThreadCreation {
        source_id,
        child_id,
        receipt: admission.reserve_creation(child_id)?,
        dynamic_tools,
    }))
}

async fn local_directory(path: &Path) -> Option<PathBuf> {
    if !path.is_absolute() {
        return None;
    }
    let path = tokio::fs::canonicalize(path).await.ok()?;
    tokio::fs::metadata(&path)
        .await
        .ok()?
        .is_dir()
        .then_some(path)
}
