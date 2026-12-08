//! Shared native MAv2 child preparation and spawning.
//!
//! Callers supply captured step settings; the configured agent backend owns child lifetimes.

use crate::agent::api::AgentInput;
use crate::agent::api::SpawnRequest;
use crate::agent::child_config::SpawnConfigOptions;
use crate::agent::child_config::prepare_agent_spawn_config;
use crate::agent::exceeds_thread_spawn_depth_limit;
use crate::agent::helper_daybreak::turn::explicit_program_for_spawn;
use crate::agent::next_thread_spawn_depth;
use crate::agent::role::DEFAULT_ROLE_NAME;
use crate::agent::role::resolve_role_config;
use crate::agent::types::AgentMessage;
use crate::agent::types::LiveAgent;
use crate::agent::types::MessageDeliveryMode;
use crate::agent::types::SpawnAgentForkMode;
use crate::agent::types::SpawnAgentOptions;
use crate::agent::types::SpawnProgramSource;
use crate::codex_thread::ThreadConfigSnapshot;
use crate::config::Config;
use crate::session::multi_agents::resolve_usage_hints;
use crate::session::session::Session;
use crate::session::step_context::StepContext;
use crate::tools::handlers::multi_agents_common::record_collab_spawn_failure;
use codex_config::config_toml::AgentRoleForkTurns;
use codex_prompts::ResolvedMultiAgentMessages;
use codex_protocol::AgentPath;
use codex_protocol::error::CodexErr;
use codex_protocol::openai_models::ReasoningEffort;
use codex_protocol::protocol::SessionSource;
use codex_protocol::protocol::SubAgentSource;
use codex_tool_call_id::ToolCallId;

/// Child creation options; omitted overrides retain native MAv2 inheritance and role rules.
pub struct ThreadCreateRequest {
    pub task_name: String,
    /// `None` starts fresh; `FullHistory` uses native fork preparation.
    pub fork_mode: Option<SpawnAgentForkMode>,
    pub agent_type: Option<String>,
    pub model: Option<String>,
    pub reasoning_effort: Option<ReasoningEffort>,
    pub service_tier: Option<String>,
}

pub(crate) struct ThreadSpawnRequest {
    pub task_name: String,
    pub spawn_arguments: String,
    /// Explicit encoding: hosts normally provide plaintext; native tools can forward ciphertext.
    pub message: AgentMessage,
    /// `None` starts fresh; `FullHistory` uses native fork preparation.
    pub fork_mode: Option<SpawnAgentForkMode>,
    pub agent_type: Option<String>,
    pub model: Option<String>,
    pub reasoning_effort: Option<ReasoningEffort>,
    pub service_tier: Option<String>,
}

impl ThreadSpawnRequest {
    pub(crate) fn into_parts(
        self,
    ) -> Result<(ThreadCreateRequest, AgentMessage), ThreadSpawnError> {
        let message_text = match &self.message {
            AgentMessage::Plaintext(text) | AgentMessage::Encrypted(text) => text,
        };
        if message_text.trim().is_empty() {
            return Err(ThreadSpawnError::Preparation(
                "Empty message can't be sent to an agent".to_string(),
            ));
        }
        Ok((
            ThreadCreateRequest {
                task_name: self.task_name,
                fork_mode: self.fork_mode,
                agent_type: self.agent_type,
                model: self.model,
                reasoning_effort: self.reasoning_effort,
                service_tier: self.service_tier,
            },
            self.message,
        ))
    }
}

pub(crate) struct ChildSpawnSettings {
    pub(crate) config: Config,
    pub(crate) source: SessionSource,
    pub(crate) options: SpawnAgentOptions,
}

/// Child runtime and its effective configuration.
pub struct ThreadSpawnResult {
    pub agent: LiveAgent,
    pub config: ThreadConfigSnapshot,
    pub task_name: AgentPath,
}

/// Separates preparation errors from backend failures to preserve native tool error reporting.
#[derive(Debug, thiserror::Error)]
pub enum ThreadSpawnError {
    #[error("{0}")]
    Preparation(String),
    #[error(transparent)]
    Backend(#[from] CodexErr),
}

pub(crate) async fn spawn(
    session: &Session,
    step_context: &StepContext,
    call_id: &ToolCallId,
    request: ThreadSpawnRequest,
    environment_ids: Option<Vec<String>>,
) -> Result<ThreadSpawnResult, ThreadSpawnError> {
    let spawn_arguments = request.spawn_arguments.clone();
    let (request, message) = request.into_parts()?;
    let communication_prompt = match &message {
        AgentMessage::Plaintext(text) => Some(text.clone()),
        AgentMessage::Encrypted(_) => None,
    };
    let (mut settings, task_name) = prepare(session, step_context, call_id, request).await?;
    if let Some(ids) = environment_ids {
        let selected = step_context
            .inherited_environments
            .select_for_child(&ids)
            .map_err(ThreadSpawnError::Preparation)?;
        settings.options.environments = Some(selected);
        settings.config.spawn_environment_ids = Some(ids);
    }
    settings.options.spawn_arguments = Some(spawn_arguments);
    let fork_mode = settings.options.fork_mode.clone();
    let request = SpawnRequest {
        caller: session.thread_id,
        config: settings.config,
        input: AgentInput::Message {
            message,
            mode: MessageDeliveryMode::TriggerTurn,
            source_tool_call_id: session
                .services
                .rollout_thread_trace
                .is_enabled()
                .then(|| call_id.clone()),
        },
        source: settings.source,
        options: settings.options,
    };
    let (agent, config) = session
        .services
        .agent_control
        .spawn(request)
        .await
        .map_err(|err| {
            let turn = &step_context.turn;
            record_collab_spawn_failure(
                &turn.session_telemetry,
                turn.config.apps_mcp_product_sku.as_deref(),
                &err,
                call_id,
                &turn.sub_id,
                fork_mode.as_ref(),
                turn.multi_agent_version,
            );
            ThreadSpawnError::Backend(err)
        })?;
    step_context
        .turn
        .session_telemetry
        .record_multi_agent_spawned(
            session.session_id(),
            &step_context.turn.sub_id,
            agent.thread_id,
        );
    if let Some(prompt) = communication_prompt {
        crate::tools::handlers::multi_agents_v2::emit_inter_agent_communication(
            session,
            &step_context.turn,
            call_id,
            codex_protocol::items::CollabAgentTool::SpawnAgent,
            agent.thread_id,
            prompt,
        )
        .await;
    }
    Ok(ThreadSpawnResult {
        agent,
        config,
        task_name,
    })
}

/// Prepare the native child settings without choosing its coordination backend.
pub(crate) async fn prepare(
    session: &Session,
    step_context: &StepContext,
    call_id: &str,
    request: ThreadCreateRequest,
) -> Result<(ChildSpawnSettings, AgentPath), ThreadSpawnError> {
    let turn = &step_context.turn;
    if turn
        .config
        .subagent_collaboration_disabled(&turn.session_source)
    {
        return Err(ThreadSpawnError::Preparation(
            "This subagent is not allowed to spawn agents.".to_string(),
        ));
    }
    let child_depth = next_thread_spawn_depth(&turn.session_source);
    if exceeds_thread_spawn_depth_limit(child_depth, turn.config.agent_max_depth) {
        return Err(ThreadSpawnError::Preparation(
            "Agent depth limit reached. Solve the task yourself.".to_string(),
        ));
    }
    let ThreadCreateRequest {
        task_name,
        fork_mode,
        agent_type,
        model,
        reasoning_effort,
        service_tier,
    } = request;
    let role_name = agent_type
        .as_deref()
        .map(str::trim)
        .filter(|role| !role.is_empty());
    let requested_full_history = fork_mode.is_some();
    let fork_mode = match resolve_role_config(&turn.config, role_name.unwrap_or(DEFAULT_ROLE_NAME))
        .and_then(|role| role.fork_turns)
    {
        Some(AgentRoleForkTurns::None) => None,
        None => fork_mode,
    };
    let prepared = prepare_agent_spawn_config(
        session,
        step_context,
        SpawnConfigOptions {
            full_history_fork: fork_mode.is_some(),
            requested_full_history,
            role_name,
            model: model.as_deref(),
            reasoning_effort,
            service_tier,
        },
    )
    .await
    .map_err(ThreadSpawnError::Preparation)?;
    let config = prepared.config;
    let task_name = turn
        .session_source
        .get_agent_path()
        .unwrap_or_else(AgentPath::root)
        .join(&task_name)
        .map_err(ThreadSpawnError::Preparation)?;
    let spawn_source = SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
        parent_thread_id: session.thread_id,
        depth: child_depth,
        agent_path: Some(task_name.clone()),
        agent_nickname: None,
        agent_role: prepared.role_name,
    });
    let multi_agent_v2_usage_hints = if matches!(fork_mode, Some(SpawnAgentForkMode::FullHistory))
        && turn.multi_agent_version.uses_v2_runtime()
        && config.subagent_tools.collaboration
    {
        let child_model_info = if prepared.model_info.slug == turn.model_info().slug
            && config.model_provider_id == turn.config.model_provider_id
        {
            turn.model_info()
        } else {
            prepared.model_info.as_ref()
        };
        let child_multi_agent_messages =
            ResolvedMultiAgentMessages::for_roles(turn.multi_agent_version, Some(child_model_info));
        Some(resolve_usage_hints(
            &config.multi_agent_v2,
            child_multi_agent_messages,
            !config.update_plan_enabled && config.model_catalog.is_none(),
        ))
    } else {
        None
    };
    Ok((
        ChildSpawnSettings {
            config,
            source: spawn_source,
            options: SpawnAgentOptions {
                spawn_arguments: None,
                service_tier: prepared.service_tier,
                request_country: step_context.settings.request_country().clone(),
                fork_parent_spawn_call_id: fork_mode.as_ref().map(|_| call_id.to_string()),
                fork_mode,
                parent_thread_id: Some(session.thread_id),
                parent_turn_id: Some(turn.sub_id.clone()),
                root_turn_id: turn.turn_metadata_state.root_turn_id(),
                inherited_client_metadata: turn.turn_metadata_state.client_metadata_for_child(),
                turn_trigger: turn.turn_metadata_state.current_turn_trigger(),
                environments: Some(step_context.inherited_environments.clone()),
                disabled_plugin_ids: Some(turn.disabled_plugin_ids.clone()),
                multi_agent_v2_usage_hints,
                cyber_access_program: explicit_program_for_spawn(turn),
                cyber_access_program_source: SpawnProgramSource::ParentTurn,
            },
        },
        task_name,
    ))
}
