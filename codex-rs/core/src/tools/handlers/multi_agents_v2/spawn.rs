use super::*;
use crate::agent::types::SpawnAgentForkMode;
use crate::thread_spawn::ThreadSpawnError;
use crate::thread_spawn::ThreadSpawnRequest;
use crate::tools::handlers::multi_agents_spec::SpawnAgentToolOptions;
use crate::tools::handlers::multi_agents_spec::create_spawn_agent_tool_v2;
use crate::tools::handlers::multi_agents_v2::message_tool::message_content;
use codex_tools::ToolSpec;
use std::num::NonZeroUsize;
use std::sync::OnceLock;

#[derive(Default)]
pub(crate) struct Handler {
    options: SpawnAgentToolOptions,
    description_override: Option<String>,
    /// Planning one step reads the spec several times.
    spec: OnceLock<ToolSpec>,
}

impl Handler {
    pub(crate) fn new(
        options: SpawnAgentToolOptions,
        description_override: Option<String>,
    ) -> Self {
        Self {
            options,
            description_override,
            spec: OnceLock::new(),
        }
    }
}

impl ToolExecutor<ToolInvocation> for Handler {
    fn tool_name(&self) -> ToolName {
        ToolName::plain("spawn_agent")
    }

    fn spec(&self) -> ToolSpec {
        self.spec
            .get_or_init(|| {
                create_spawn_agent_tool_v2(
                    self.options.clone(),
                    self.description_override.as_deref(),
                )
            })
            .clone()
    }

    fn handle(&self, invocation: ToolInvocation) -> codex_tools::ToolExecutorFuture<'_> {
        Box::pin(handle_spawn_agent(invocation, &self.options))
    }
}

async fn handle_spawn_agent(
    invocation: ToolInvocation,
    options: &SpawnAgentToolOptions,
) -> Result<Box<dyn ToolOutput>, FunctionCallError> {
    let ToolInvocation {
        session,
        step_context,
        payload,
        call_id,
        source,
        ..
    } = invocation;
    let turn = &step_context.turn;
    let arguments = function_arguments(payload)?;
    let args: SpawnAgentArgs = parse_arguments(&arguments)?;
    if args.environment_ids.is_some()
        && !turn
            .config
            .multi_agent_v2
            .expose_spawn_agent_environment_ids
    {
        return Err(FunctionCallError::RespondToModel(
            "environment_ids is disabled".to_string(),
        ));
    }
    let fork_mode = args.fork_mode()?;
    let service_tier = args
        .service_tier
        .filter(|_| options.expose_service_tier && options.expose_spawn_agent_model_overrides);
    let mut spawn_arguments: serde_json::Value = parse_arguments(&arguments)?;
    if let Some(arguments) = spawn_arguments.as_object_mut() {
        arguments.remove("message");
        if service_tier.is_none() {
            arguments.remove("service_tier");
        }
    }
    let spawn_arguments = serde_json::to_string_pretty(&spawn_arguments)
        .map_err(|err| FunctionCallError::RespondToModel(err.to_string()))?;
    let message = message_content(args.message)?;
    if options.require_spawn_agent_model
        && options.expose_spawn_agent_model_overrides
        && args
            .model
            .as_deref()
            .is_none_or(|model| model.trim().is_empty())
    {
        return Err(FunctionCallError::RespondToModel(
            "model is required; specify the model name".to_string(),
        ));
    }
    let role_name = args.agent_type.trim();
    if role_name.is_empty() {
        return Err(FunctionCallError::RespondToModel(
            "agent_type must not be blank".to_string(),
        ));
    }

    let spawned = crate::thread_spawn::spawn(
        &session,
        &step_context,
        &call_id,
        ThreadSpawnRequest {
            task_name: args.task_name,
            spawn_arguments,
            message: AgentMessage::Plaintext(message),
            fork_mode,
            agent_type: Some(role_name.to_string()),
            model: args.model,
            reasoning_effort: args.reasoning_effort,
            service_tier,
        },
        args.environment_ids,
    )
    .await
    .map_err(|err| match err {
        ThreadSpawnError::Preparation(message) => FunctionCallError::RespondToModel(message),
        ThreadSpawnError::Backend(err) => collab_spawn_error(err),
    })?;
    let spawned_agent = spawned.agent;
    let agent_snapshot = spawned.config;
    let new_agent_path = spawned.task_name;
    let new_thread_id = spawned_agent.thread_id;
    let nickname = agent_snapshot
        .session_source
        .get_nickname()
        .or(spawned_agent.metadata.agent_nickname);
    record_guardian_handoff(&session, turn, &source, &new_agent_path).await;
    emit_sub_agent_activity(
        &session,
        turn,
        SubAgentActivityItem {
            model: Some(agent_snapshot.model),
            reasoning_effort: agent_snapshot.reasoning_effort,
            id: call_id.into(),
            agent_thread_id: new_thread_id,
            agent_path: new_agent_path.clone(),
            kind: SubAgentActivityKind::Started,
        },
    )
    .await;
    turn.session_telemetry.counter(
        "codex.multi_agent.spawn",
        /*inc*/ 1,
        &[("role", role_name), ("version", "v2")],
    );
    let task_name = String::from(new_agent_path);

    let hide_agent_metadata = turn.config.multi_agent_v2.hide_spawn_agent_metadata;
    let output = if hide_agent_metadata {
        SpawnAgentResult::HiddenMetadata { task_name }
    } else {
        SpawnAgentResult::WithNickname {
            task_name,
            nickname,
        }
    };
    Ok(agent_tool_output("spawn_agent", output))
}

impl CoreToolRuntime for Handler {
    fn matches_kind(&self, payload: &ToolPayload) -> bool {
        matches!(payload, ToolPayload::Function { .. })
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SpawnAgentArgs {
    message: String,
    task_name: String,
    agent_type: String,
    model: Option<String>,
    reasoning_effort: Option<ReasoningEffort>,
    service_tier: Option<String>,
    #[serde(default, deserialize_with = "deserialize_environment_ids")]
    environment_ids: Option<Vec<String>>,
    fork_turns: Option<String>,
    fork_context: Option<bool>,
}

// Reject explicit null instead of silently falling back to unrestricted inheritance.
fn deserialize_environment_ids<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Vec<String>>, D::Error> {
    Vec::deserialize(deserializer)
        .map(Some)
        .map_err(|_| serde::de::Error::custom("environment_ids must be an array of strings"))
}

impl SpawnAgentArgs {
    fn fork_mode(&self) -> Result<Option<SpawnAgentForkMode>, FunctionCallError> {
        if self.fork_context.is_some() {
            return Err(FunctionCallError::RespondToModel(
                "fork_context is not supported in MultiAgentV2; use fork_turns instead".to_string(),
            ));
        }

        let fork_turns = self
            .fork_turns
            .as_deref()
            .ok_or_else(|| FunctionCallError::RespondToModel("fork_turns is required".to_string()))
            .map(str::trim)?;

        if fork_turns.eq_ignore_ascii_case("none") {
            return Ok(None);
        }
        // Accept legacy turn counts without limiting the inherited history.
        if fork_turns.is_empty()
            || fork_turns.eq_ignore_ascii_case("all")
            || fork_turns.parse::<NonZeroUsize>().is_ok()
        {
            return Ok(Some(SpawnAgentForkMode::FullHistory));
        }

        Err(FunctionCallError::RespondToModel(
            "fork_turns must be `none` or `all`".to_string(),
        ))
    }
}

#[derive(Debug, Serialize)]
#[serde(untagged)]
pub(crate) enum SpawnAgentResult {
    WithNickname {
        task_name: String,
        nickname: Option<String>,
    },
    HiddenMetadata {
        task_name: String,
    },
}
