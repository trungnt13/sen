use crate::agent::model_catalog::CONTEXT_WINDOW_SCOPE;
use crate::agent::model_catalog::model_catalog_details;
use codex_protocol::openai_models::ModelPreset;
use codex_protocol::protocol::MultiAgentVersion;
use codex_tools::JsonSchema;
use codex_tools::ResponsesApiTool;
use codex_tools::ToolSpec;
use serde_json::Value;
use serde_json::json;
use std::collections::BTreeMap;
use std::collections::HashMap;
use std::sync::Arc;

const SPAWN_AGENT_REQUIRED_MODEL_GUIDANCE: &str =
    "Specify the model for every spawn, following instructions from the user or task.";
const SPAWN_AGENT_INHERITED_MODEL_GUIDANCE: &str = "Spawned agents inherit your current model by default. Omit `model` to use that preferred default; set `model` only when an explicit override is needed.";
const SPAWN_AGENT_INHERITED_MODEL_GUIDANCE_V2: &str = "Spawned agents inherit your current model by default. Do not set the `model` field unless the user explicitly asks for a different model.";
const SPAWN_AGENT_MODEL_CATALOG_GUIDANCE: &str =
    "Pick model overrides from the latest <model_catalog> listing.";
const SPAWN_AGENT_MODEL_OVERRIDE_DESCRIPTION: &str = "Model override for the new agent, taking precedence over the role model. Role effort constraints still apply. Omit unless an explicit override is needed.";
const MAX_REASONING_EFFORT_CHARS_IN_SPAWN_AGENT_DESCRIPTION: usize = 64;

#[derive(Debug, Clone)]
pub struct SpawnAgentToolOptions {
    pub available_models: Vec<ModelPreset>,
    pub(crate) model_catalog_details: Arc<HashMap<String, String>>,
    pub subagent_model_list: Option<Vec<String>>,
    pub agent_type_description: String,
    pub expose_agent_type: bool,
    pub hide_agent_type_model_reasoning: bool,
    pub expose_spawn_agent_model_overrides: bool,
    pub require_spawn_agent_model: bool,
    pub expose_service_tier: bool,
    pub expose_environment_ids: bool,
    pub spawned_agents_can_spawn: bool,
    pub multi_agent_version: MultiAgentVersion,
    pub include_model_catalog_in_spawn_agent_list: bool,
    pub model_catalog_in_context: bool,
    pub hide_model_catalog_in_context: bool,
    pub usage_hint_text: Option<String>,
}

impl Default for SpawnAgentToolOptions {
    fn default() -> Self {
        Self {
            available_models: Vec::new(),
            model_catalog_details: Arc::default(),
            subagent_model_list: None,
            agent_type_description: String::new(),
            expose_agent_type: true,
            hide_agent_type_model_reasoning: false,
            expose_spawn_agent_model_overrides: false,
            require_spawn_agent_model: false,
            expose_service_tier: false,
            expose_environment_ids: false,
            spawned_agents_can_spawn: false,
            multi_agent_version: MultiAgentVersion::Disabled,
            include_model_catalog_in_spawn_agent_list: true,
            model_catalog_in_context: false,
            hide_model_catalog_in_context: false,
            usage_hint_text: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WaitAgentTimeoutOptions {
    pub default_timeout_ms: i64,
    pub min_timeout_ms: i64,
    pub max_timeout_ms: i64,
}

impl Default for WaitAgentTimeoutOptions {
    fn default() -> Self {
        Self {
            default_timeout_ms: super::multi_agents_common::DEFAULT_WAIT_TIMEOUT_MS,
            min_timeout_ms: super::multi_agents_common::MIN_WAIT_TIMEOUT_MS,
            max_timeout_ms: super::multi_agents_common::MAX_WAIT_TIMEOUT_MS,
        }
    }
}

pub fn create_spawn_agent_tool_v2(
    options: SpawnAgentToolOptions,
    description_override: Option<&str>,
) -> ToolSpec {
    let require_model =
        options.require_spawn_agent_model && options.expose_spawn_agent_model_overrides;
    let available_models_description = (options.include_model_catalog_in_spawn_agent_list
        && !options.model_catalog_in_context
        && options.expose_spawn_agent_model_overrides)
        .then(|| {
            let heading = if require_model {
                "Available model overrides"
            } else {
                "Available model overrides (optional; inherited parent model is preferred)"
            };
            spawn_agent_models_description(
                &options.available_models,
                options.multi_agent_version,
                options.subagent_model_list.as_deref(),
                &options.model_catalog_details,
                heading,
                /*include_service_tiers*/ false,
            )
        });
    let model_guidance = if require_model {
        Some(SPAWN_AGENT_REQUIRED_MODEL_GUIDANCE)
    } else if options.model_catalog_in_context {
        options
            .expose_spawn_agent_model_overrides
            .then_some(SPAWN_AGENT_INHERITED_MODEL_GUIDANCE_V2)
    } else {
        (options.expose_spawn_agent_model_overrides && !options.hide_agent_type_model_reasoning)
            .then_some(SPAWN_AGENT_INHERITED_MODEL_GUIDANCE)
    };
    let mut properties = spawn_agent_common_properties_v2(&options.agent_type_description);
    if options.expose_environment_ids {
        properties.insert(
            "environment_ids".to_string(),
            JsonSchema::array(
                JsonSchema::string(/*description*/ None),
                Some("Limit the child and its descendants to these ready, inheritable environment IDs. Omit to inherit as usual. An empty list grants no execution environments.".to_string()),
            ),
        );
    }
    if !options.expose_agent_type {
        properties.remove("agent_type");
    }
    if !options.expose_spawn_agent_model_overrides {
        properties.remove("model");
        properties.remove("reasoning_effort");
    } else if options.expose_service_tier {
        properties.insert(
            "service_tier".to_string(),
            JsonSchema::string(Some(
                "Service tier override for this agent. Use `default` or a tier supported by its model. Omit unless explicitly requested.".to_string(),
            )),
        );
    }
    properties.insert(
        "task_name".to_string(),
        JsonSchema::string(Some(
            "Task name for the new agent. Use lowercase letters, digits, and underscores."
                .to_string(),
        )),
    );

    let mut parameters = JsonSchema::object(
        properties,
        Some(vec!["task_name".to_string(), "message".to_string()]),
        Some(false.into()),
    );
    require_spawn_agent_fork_turns(&mut parameters);
    if require_model {
        require_spawn_agent_model(&mut parameters);
    }

    ToolSpec::Function(ResponsesApiTool {
        name: "spawn_agent".to_string(),
        description: spawn_agent_tool_description_v2(
            available_models_description.as_deref(),
            options.include_model_catalog_in_spawn_agent_list && options.model_catalog_in_context,
            (options.expose_spawn_agent_model_overrides && !options.hide_model_catalog_in_context)
                .then_some(SPAWN_AGENT_MODEL_CATALOG_GUIDANCE),
            model_guidance,
            options.usage_hint_text,
            description_override,
            options.spawned_agents_can_spawn,
        ),
        strict: false,
        defer_loading: None,
        parameters,
        output_schema: Some(
            spawn_agent_output_schema_v2(options.hide_agent_type_model_reasoning).into(),
        ),
    })
}

pub fn create_send_message_tool() -> ToolSpec {
    let properties = BTreeMap::from([
        (
            "target".to_string(),
            JsonSchema::string(Some(
                "Relative or canonical task name to message (from spawn_agent).".to_string(),
            )),
        ),
        (
            "message".to_string(),
            JsonSchema::string(Some(
                "Message text to queue on the target agent.".to_string(),
            )),
        ),
    ]);

    ToolSpec::Function(ResponsesApiTool {
        name: "send_message".to_string(),
        description: "Send a message to an existing agent. The message will be delivered promptly. Does not trigger a new turn. Busy Claude Code agents receive it after their current native tool finishes, without stopping work; use interrupt_agent first to redirect urgently. Idle agents remain queued."
            .to_string(),
        strict: false,
        defer_loading: None,
        parameters: JsonSchema::object(
            properties,
            Some(vec!["target".to_string(), "message".to_string()]),
            Some(false.into()),
        ),
        output_schema: None,
    })
}

pub fn create_followup_task_tool() -> ToolSpec {
    let properties = BTreeMap::from([
        (
            "target".to_string(),
            JsonSchema::string(Some(
                "Agent id or canonical task name to send a follow-up task to (from spawn_agent)."
                    .to_string(),
            )),
        ),
        (
            "message".to_string(),
            JsonSchema::string(Some(
                "Message text to send to the target agent.".to_string(),
            )),
        ),
    ]);

    ToolSpec::Function(ResponsesApiTool {
        name: "followup_task".to_string(),
        description: "Send a follow-up task to an existing non-root target agent and trigger a turn if it is idle. If the target is already running, deliver the task promptly at message boundaries while sampling, or after the pending tool call completes."
            .to_string(),
        strict: false,
        defer_loading: None,
        parameters: JsonSchema::object(properties, Some(vec!["target".to_string(), "message".to_string()]), Some(false.into())),
        output_schema: None,
    })
}

pub fn create_wait_agent_tool_v2(options: WaitAgentTimeoutOptions) -> ToolSpec {
    ToolSpec::Function(ResponsesApiTool {
        name: "wait_agent".to_string(),
        description: "Wait for a mailbox update from any live agent, including queued messages and final-status notifications. The wait also ends early when new user input is steered into the active turn. Does not return the content; returns either a summary of which agents have updates (if any), an interruption summary for steered input, or a timeout summary if no activity arrives before the deadline."
            .to_string(),
        strict: false,
        defer_loading: None,
        parameters: wait_agent_tool_parameters_v2(options),
        output_schema: Some(wait_output_schema_v2().into()),
    })
}

pub fn create_list_agents_tool() -> ToolSpec {
    let properties = BTreeMap::from([(
        "path_prefix".to_string(),
        JsonSchema::string(Some(
            "Task-path prefix filter without a trailing slash. Omit to list all live agents."
                .to_string(),
        )),
    )]);

    ToolSpec::Function(ResponsesApiTool {
        name: "list_agents".to_string(),
        description:
            "List live agents in the current root thread tree. Optionally filter by task-path prefix."
                .to_string(),
        strict: false,
        defer_loading: None,
        parameters: JsonSchema::object(properties, /*required*/ None, Some(false.into())),
        output_schema: Some(list_agents_output_schema().into()),
    })
}

pub fn create_stop_agent_tool() -> ToolSpec {
    let properties = BTreeMap::from([(
        "target".to_string(),
        JsonSchema::string(Some(
            "Relative or canonical task name of the worker to stop.".to_string(),
        )),
    )]);

    ToolSpec::Function(ResponsesApiTool {
        name: "stop_agent".to_string(),
        description: "Stop a worker's current turn and release its slot. A message resumes the worker. If one is already queued, the worker can reclaim the slot immediately. Target your own path to finish after this batch unless new input is waiting or a send failed.".to_string(),
        strict: false,
        defer_loading: None,
        parameters: JsonSchema::object(properties, Some(vec!["target".to_string()]), Some(false.into())),
        output_schema: None,
    })
}

pub fn create_interrupt_agent_tool_v2() -> ToolSpec {
    let properties = BTreeMap::from([(
        "target".to_string(),
        JsonSchema::string(Some(
            "Agent id or canonical task name to interrupt (from spawn_agent).".to_string(),
        )),
    )]);

    ToolSpec::Function(ResponsesApiTool {
        name: "interrupt_agent".to_string(),
        description: "Interrupt an agent's current turn, if any, and return its previous status. The agent remains available for messages and follow-up tasks.".to_string(),
        strict: false,
        defer_loading: None,
        parameters: JsonSchema::object(properties, Some(vec!["target".to_string()]), Some(false.into())),
        output_schema: Some(
            agent_previous_status_output_schema(
                "The agent status observed before the interrupt request was handled.",
            )
            .into(),
        ),
    })
}

fn agent_status_output_schema() -> Value {
    json!({
        "oneOf": [
            {
                "type": "string",
                "enum": ["pending_init", "running", "interrupted", "shutdown", "not_found"]
            },
            {
                "type": "object",
                "properties": {
                    "completed": {
                        "type": ["string", "null"]
                    }
                },
                "required": ["completed"],
                "additionalProperties": false
            },
            {
                "type": "object",
                "properties": {
                    "errored": {
                        "type": "string"
                    }
                },
                "required": ["errored"],
                "additionalProperties": false
            }
        ]
    })
}

fn spawn_agent_output_schema_v2(hide_agent_metadata: bool) -> Value {
    if hide_agent_metadata {
        return json!({
            "type": "object",
            "properties": {
                "task_name": {
                    "type": "string",
                    "description": "Canonical task name for the spawned agent."
                }
            },
            "required": ["task_name"],
            "additionalProperties": false
        });
    }

    json!({
        "type": "object",
        "properties": {
            "task_name": {
                "type": "string",
                "description": "Canonical task name for the spawned agent."
            },
            "nickname": {
                "type": ["string", "null"],
                "description": "User-facing nickname for the spawned agent when available."
            }
        },
        "required": ["task_name", "nickname"],
        "additionalProperties": false
    })
}

fn list_agents_output_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "agents": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "agent_name": {
                            "type": "string",
                            "description": "Canonical task name for the agent when available, otherwise the agent id."
                        },
                        "agent_status": {
                            "description": "Last known status of the agent.",
                            "allOf": [agent_status_output_schema()]
                        }
                    },
                    "required": ["agent_name", "agent_status"],
                    "additionalProperties": false
                },
                "description": "Live agents visible in the current root thread tree."
            }
        },
        "required": ["agents"],
        "additionalProperties": false
    })
}

fn wait_output_schema_v2() -> Value {
    json!({
        "type": "object",
        "properties": {
            "message": {
                "type": "string",
                "description": "Brief wait summary without the agent's final content, including any timeout adjustment."
            },
            "timed_out": {
                "type": "boolean",
                "description": "Whether the wait call returned because no mailbox update arrived before the timeout."
            }
        },
        "required": ["message", "timed_out"],
        "additionalProperties": false
    })
}

fn agent_previous_status_output_schema(previous_status_description: &str) -> Value {
    json!({
        "type": "object",
        "properties": {
            "previous_status": {
                "description": previous_status_description,
                "allOf": [agent_status_output_schema()]
            }
        },
        "required": ["previous_status"],
        "additionalProperties": false
    })
}

fn spawn_agent_common_properties_v2(agent_type_description: &str) -> BTreeMap<String, JsonSchema> {
    BTreeMap::from([
        (
            "message".to_string(),
            JsonSchema::string(Some(
                "Initial plain-text task for the new agent.".to_string(),
            )),
        ),
        (
            "agent_type".to_string(),
            JsonSchema::string(Some(format!(
                "Agent type override for the new agent. Set it only when the user, an applicable `AGENTS.md` or a skill asks for a role. The selected role applies regardless of how much parent history is inherited.\n{agent_type_description}"
            ))),
        ),
        (
            "model".to_string(),
            JsonSchema::string(Some(SPAWN_AGENT_MODEL_OVERRIDE_DESCRIPTION.to_string())),
        ),
        (
            "reasoning_effort".to_string(),
            JsonSchema::string(Some(
                "Reasoning effort override for the new agent. Omit to inherit the parent effort."
                    .to_string(),
            )),
        ),
    ])
}

pub(crate) fn require_spawn_agent_fork_turns(parameters: &mut JsonSchema) {
    parameters.properties.get_or_insert_default().insert(
        "fork_turns".to_string(),
        JsonSchema::string(Some(
            "Use `none` to skip the parent transcript or `all` to fork it. The selected role may force `none`."
                .to_string(),
        )),
    );
    let mut required = parameters.required.take().unwrap_or_default().into_vec();
    if !required.iter().any(|name| name == "fork_turns") {
        required.push("fork_turns".to_string());
    }
    parameters.required = Some(required.into_boxed_slice());
}

pub(crate) fn require_spawn_agent_model(parameters: &mut JsonSchema) {
    parameters.properties.get_or_insert_default().insert(
        "model".to_string(),
        JsonSchema::string(Some(
            "Required model for the new agent. Takes precedence over the role model.".to_string(),
        )),
    );
    let mut required = parameters.required.take().unwrap_or_default().into_vec();
    if !required.iter().any(|name| name == "model") {
        required.push("model".to_string());
    }
    parameters.required = Some(required.into_boxed_slice());
}

fn spawn_agent_tool_description_v2(
    available_models_description: Option<&str>,
    model_catalog_in_context: bool,
    model_catalog_guidance: Option<&str>,
    model_guidance: Option<&str>,
    usage_hint_text: Option<String>,
    description: Option<&str>,
    spawned_agents_can_spawn: bool,
) -> String {
    let nesting = if spawned_agents_can_spawn {
        " and can spawn their own agents"
    } else {
        ", but cannot spawn agents"
    };
    let model_catalog_guidance = model_catalog_guidance.unwrap_or_default();
    let model_guidance = model_guidance.unwrap_or_default();

    let (catalog_prefix, catalog_suffix) = if model_catalog_in_context {
        (String::new(), format!("\n{model_catalog_guidance}"))
    } else {
        let available_models_description = available_models_description.unwrap_or_default();
        (
            format!("        {available_models_description}\n"),
            String::new(),
        )
    };
    let tool_description = if let Some(description) = description {
        format!(
            r#"
{catalog_prefix}        {description}
{model_guidance}{catalog_suffix}"#
        )
    } else {
        format!(
            r#"
{catalog_prefix}        Spawns an agent to work on the specified task. If your current task is `/root/task1` and you spawn_agent with task_name "task_3" the agent will have canonical task name `/root/task1/task_3`.
You are then able to refer to this agent as `task_3` or `/root/task1/task_3` interchangeably. However an agent `/root/task2/task_3` would only be able to communicate with this agent via its canonical name `/root/task1/task_3`.
Codex-runtime agents will have the same tools as you{nesting}.
{model_guidance}{catalog_suffix}
It will be able to send you and other running agents messages, and its final answer will be provided to you when it finishes.
The new agent's canonical task name will be provided to it along with the message.

If the parent transcript is not forked, include the context needed for the task in `message`."#
        )
    };

    let tool_description = format!(
        "{tool_description}\nUse `fork_turns=\"none\"` when the parent or child uses a native runtime or when their providers differ. Native runtime models use their native instructions, tools and permissions. Cursor agents cannot call agent messaging tools; their final answer is still returned."
    );

    if let Some(usage_hint_text) = usage_hint_text {
        return format!(
            r#"
        {tool_description}
{usage_hint_text}"#
        );
    }
    tool_description
}

pub(crate) fn spawn_agent_models_description(
    models: &[ModelPreset],
    multi_agent_version: MultiAgentVersion,
    configured: Option<&[String]>,
    model_details: &HashMap<String, String>,
    heading: &str,
    include_service_tiers: bool,
) -> String {
    let visible_models = match crate::agent::model_catalog::advertised_models(
        models,
        multi_agent_version,
        configured,
    ) {
        Ok(models) => models,
        Err(error) => return error,
    };
    if visible_models.is_empty() && multi_agent_version.uses_v2_runtime() && configured.is_some() {
        return "No model overrides are advertised by subagent_model_list.".to_string();
    }
    if visible_models.is_empty() {
        return "No picker-visible model overrides are currently loaded.".to_string();
    }

    const MAX_RENDERED_BYTES: usize = 1_000;
    const OMITTED_NOTICE: &str = "\nAdditional model choices omitted.";
    let mut catalog = format!("{heading}:\n{CONTEXT_WINDOW_SCOPE}");
    for model in visible_models {
        let default_reasoning_effort = &model.default_reasoning_effort;
        let efforts = model
            .supported_reasoning_efforts
            .iter()
            .map(|preset| {
                let effort = preset.effort.as_str();
                let effort = match effort
                    .char_indices()
                    .nth(MAX_REASONING_EFFORT_CHARS_IN_SPAWN_AGENT_DESCRIPTION)
                {
                    Some((index, _)) => &effort[..index],
                    None => effort,
                };
                if &preset.effort == default_reasoning_effort {
                    format!("{effort} (default)")
                } else {
                    effort.to_string()
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        let reasoning_efforts_suffix = if efforts.is_empty() {
            String::new()
        } else {
            format!(" Reasoning efforts: {efforts}.")
        };
        let service_tiers_suffix = if include_service_tiers && !model.service_tiers.is_empty() {
            let service_tiers = model
                .service_tiers
                .iter()
                .map(|tier| tier.id.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            format!(" Service tiers: {service_tiers}.")
        } else {
            String::new()
        };
        let model_slug = &model.model;
        let description = &model.description;
        let details = model_catalog_details(model_details, model_slug);
        let line = format!(
            "\n- `{model_slug}`: {description}{reasoning_efforts_suffix}{service_tiers_suffix} {details}"
        );
        if catalog.len() + line.len() + OMITTED_NOTICE.len() > MAX_RENDERED_BYTES {
            catalog.push_str(OMITTED_NOTICE);
            break;
        }
        catalog.push_str(&line);
    }
    catalog
}

fn wait_agent_tool_parameters_v2(options: WaitAgentTimeoutOptions) -> JsonSchema {
    let properties = BTreeMap::from([(
        "timeout_ms".to_string(),
        JsonSchema::number(Some(format!(
            "Timeout in milliseconds. Defaults to {}, min {}, max {}.",
            options.default_timeout_ms, options.min_timeout_ms, options.max_timeout_ms,
        ))),
    )]);

    let mut parameters = JsonSchema::object(properties, /*required*/ None, Some(false.into()));
    codex_tools::require_wait_reason(&mut parameters);
    parameters
}

#[cfg(test)]
#[path = "multi_agents_spec_tests.rs"]
mod tests;
