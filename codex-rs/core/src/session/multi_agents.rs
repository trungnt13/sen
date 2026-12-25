use crate::agent::types::ResolvedMultiAgentV2UsageHints;
use crate::config::Config;
use crate::config::MultiAgentV2Config;
use crate::context::MultiAgentRoleInstructions;
use crate::session::step_context::StepContext;
use codex_prompts::ResolvedMessage;
use codex_prompts::ResolvedMultiAgentMessages;
use codex_protocol::protocol::MultiAgentVersion;
use codex_protocol::protocol::SessionSource;
use codex_protocol::protocol::SubAgentSource;

pub(super) fn usage_hint_text(step_context: &StepContext) -> Option<MultiAgentRoleInstructions> {
    let turn_context = step_context.turn.as_ref();
    if !turn_context.multi_agent_version.uses_v2_runtime() {
        return None;
    }
    if turn_context
        .config
        .subagent_collaboration_disabled(&turn_context.session_source)
    {
        return Some(MultiAgentRoleInstructions::RestrictedChild);
    }

    let multi_agent_messages = ResolvedMultiAgentMessages::for_roles(
        turn_context.multi_agent_version,
        Some(&step_context.settings.model_info),
    );
    // Native parents can only delegate fresh tasks. Don't teach the general
    // history-fork policy or replace explicit role or model guidance.
    let config = &turn_context.config.multi_agent_v2;
    if crate::external_runtime::is_native_model(&step_context.settings.model_info.slug)
        && turn_context.multi_agent_version == MultiAgentVersion::V2
        && !turn_context.session_source.is_non_root_agent()
        && !config.disable_native_tools
        && config.root_agent_usage_hint_text.is_none()
        && multi_agent_messages.root.catalog_override().is_none()
        && config.requires_spawn_agent_model()
    {
        let mut hint = "Agents share your workspace. Check list_agents and reuse workers via followup_task before spawn_agent. Specify model, fork_turns=none and a self-contained assignment. Board posts are passive.".to_string();
        if config.wait_agent_enabled {
            hint.push(' ');
            hint.push_str(codex_prompts::MULTI_AGENT_WAIT_POLICY);
        }
        return Some(MultiAgentRoleInstructions::Configured(hint));
    }
    let snapshot = resolve_usage_hints(
        &turn_context.config.multi_agent_v2,
        multi_agent_messages,
        !turn_context.config.update_plan_enabled && turn_context.config.model_catalog.is_none(),
    );
    match &turn_context.session_source {
        SessionSource::SubAgent(SubAgentSource::ThreadSpawn { .. }) => snapshot
            .subagent
            .map(|role| child_role(&turn_context.config, &turn_context.session_source, role)),
        SessionSource::Cli
        | SessionSource::VSCode
        | SessionSource::Exec
        | SessionSource::Mcp
        | SessionSource::Custom(_)
        | SessionSource::Unknown => snapshot.root,
        SessionSource::Internal(_) | SessionSource::SubAgent(_) => None,
    }
}

pub(crate) fn child_role(
    config: &Config,
    source: &SessionSource,
    role: MultiAgentRoleInstructions,
) -> MultiAgentRoleInstructions {
    // Select a non-delegating role, without editing user-supplied instructions.
    if let MultiAgentRoleInstructions::Composed {
        version: MultiAgentVersion::V2,
        base,
        ..
    } = &role
        && config.child_spawn_depth(source).is_err()
    {
        let default =
            ResolvedMultiAgentMessages::for_roles(MultiAgentVersion::V2, /*model*/ None);
        let intro = if config.model_catalog.is_some() && base != default.subagent.text() {
            base.as_str()
        } else {
            "You are an agent in a team of agents collaborating to complete a task."
        };
        return MultiAgentRoleInstructions::Configured(format!(
            "{intro}\nYou cannot spawn agents. Agents share the working directory. Your final response goes to your parent."
        ));
    }
    role
}

pub(crate) fn resolve_usage_hints(
    config: &MultiAgentV2Config,
    multi_agent_messages: ResolvedMultiAgentMessages<'_>,
    omit_update_plan_instructions: bool,
) -> ResolvedMultiAgentV2UsageHints {
    let resolve_role = |configured: Option<&str>, message: ResolvedMessage<'_>| {
        // Configured roles take precedence; empty configured or catalog roles suppress fallback.
        if let Some(configured) = configured {
            return (!configured.is_empty())
                .then(|| MultiAgentRoleInstructions::Configured(configured.to_owned()));
        }

        let base = message.text();
        if base.is_empty() || config.disable_native_tools {
            return None;
        }
        Some(MultiAgentRoleInstructions::Composed {
            version: multi_agent_messages.role_version,
            base: base.to_owned(),
            omit_update_plan_instructions,
            tools_in_code_mode: multi_agent_messages
                .tools_in_code_mode
                .unwrap_or(!config.non_code_mode_only),
            wait_agent_enabled: config.wait_agent_enabled,
            expose_model_overrides: config.expose_spawn_agent_model_overrides
                && !config.requires_spawn_agent_model(),
        })
    };

    ResolvedMultiAgentV2UsageHints {
        root: resolve_role(
            config.root_agent_usage_hint_text.as_deref(),
            multi_agent_messages.root,
        ),
        subagent: resolve_role(
            config.subagent_usage_hint_text.as_deref(),
            multi_agent_messages.subagent,
        ),
    }
}
